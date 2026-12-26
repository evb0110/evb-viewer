use super::*;
use serde_json::json;

#[test]
fn the_typed_extension_selects_the_encoder_without_redirecting_the_grant() {
    for (name, format) in [
        ("a.JpEg", Format::Jpeg),
        ("a.JPG", Format::Jpeg),
        ("a.tiff", Format::Tiff),
        ("a.TIF", Format::Tiff),
        ("a.PnG", Format::Png),
    ] {
        assert_eq!(Format::Png.resolve(Path::new(name)).unwrap(), format);
    }
    assert_eq!(
        Format::MultipageTiff.resolve(Path::new("a.TiF")).unwrap(),
        Format::MultipageTiff
    );
    assert!(Format::MultipageTiff.resolve(Path::new("a.png")).is_err());
    assert!(Format::Pdf.resolve(Path::new("a.jpg")).is_err());
    for path in ["a", "a.png.exe", "a.pdf", "a.jpg.", "a.docx"] {
        assert!(Format::Jpeg.resolve(Path::new(path)).is_err());
    }
    assert!(docx::supported(Path::new("report.DoCx")));
    for path in ["a", "a.docx.exe", "a.pdf", "a.png", "a.docx."] {
        assert!(!docx::supported(Path::new(path)));
    }
}

#[test]
fn spool_is_a_partition_by_page_or_tiff_part() {
    for (format, djvu, suffixes) in [
        (Format::Png, false, ["-001", "-002"]),
        (Format::Jpeg, true, ["-page-003", "-page-019"]),
        (Format::MultipageTiff, true, ["-part-001", "-part-002"]),
    ] {
        let report = json!({"files":[
            {"suffix":suffixes[0],"length":4,"offset":0},
            {"suffix":suffixes[1],"length":5,"offset":4}
        ]});
        let decode = |report, size| format.parts(report, size, &[3, 19], djvu);
        assert_eq!(decode(report.clone(), 9).unwrap().len(), 2);
        assert!(decode(report.clone(), 10).is_err());
        for (key, value) in [
            ("offset", json!(3)),
            ("length", json!(0)),
            ("length", json!(u64::MAX)),
            ("suffix", json!("/other.png")),
            ("suffix", json!(suffixes[0])),
        ] {
            let mut bad = report.clone();
            bad["files"][1][key] = value;
            assert!(decode(bad, 9).is_err());
        }
    }
}

use crate::{
    application::grant::Grant,
    engine::ComponentGrant,
    layout::PageBox,
    pilot_edit::{NoteDraft, PilotEdit},
    store::{Store, witness},
};
use std::sync::Arc;

pub(super) fn fixture_source(root: &Path, name: &str) -> Source {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures")
        .join(name);
    let destination = root.join(fixture.file_name().unwrap());
    fs::copy(&fixture, &destination).unwrap();
    local_source(root, destination)
}

pub(super) fn local_source(root: &Path, destination: PathBuf) -> Source {
    let components = (destination.extension() == Some("djvu".as_ref())).then(Arc::default);
    Source {
        grant: Grant::acquire(destination.clone()).unwrap(),
        destination,
        lease: None,
        edits: None,
        components,
        total: 2,
        owner: 22,
        store: Store::open(&root.join("profile")).unwrap(),
    }
}

fn request(format: Format, pages: &[u32]) -> Export {
    Export {
        format,
        pages: pages.to_vec(),
        conversion: Conversion::CompactBalanced,
        bookmarks: true,
    }
}

#[test]
fn djvu_conversion_presets_match_stable_strategies_and_subsamples() {
    assert_eq!(Conversion::default(), Conversion::CompactBalanced);
    let cases = [
        (Conversion::CompactSmall, "compact-djvu-aware", 4),
        (Conversion::CompactBalanced, "compact-djvu-aware", 2),
        (Conversion::CompactArchival, "compact-djvu-aware", 1),
        (Conversion::Original, "direct", 1),
        (Conversion::Half, "direct", 2),
        (Conversion::Quarter, "direct", 4),
    ];
    for (conversion, expected_strategy, expected_subsample) in cases {
        let export = Export {
            format: Format::Pdf,
            pages: vec![1, 2],
            conversion,
            bookmarks: true,
        };
        let job = export.job(Format::Pdf, true, &[]);
        assert_eq!(job["options"]["pdfStrategy"], expected_strategy);
        assert_eq!(job["options"]["subsample"], expected_subsample);
    }
}

fn export(source: &Source, path: &Path, format: Format, pages: &[u32]) -> Outcome {
    export_in(source, path, format, pages, &Strings::default())
}

fn export_in(
    source: &Source,
    path: &Path,
    format: Format,
    pages: &[u32],
    strings: &Strings,
) -> Outcome {
    let request = request(format, pages);
    match request.choose(source, path, strings) {
        Ok(chosen) => request.run(source, chosen, &Stop::default(), strings, &mut |_, _| {}),
        Err(notice) => Outcome::Warning(notice),
    }
}

fn saved(result: Outcome) -> (Vec<PathBuf>, Vec<u32>) {
    match result {
        Outcome::Saved {
            paths, text_lost, ..
        } => (paths, text_lost),
        Outcome::Cancelled => panic!("unexpected cancellation"),
        Outcome::Warning(message) => panic!("{}", message.diagnostic_text()),
    }
}

#[test]
fn reject_stale_source_even_if_the_new_file_is_the_same_length() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("source.pdf");
    fs::write(&path, b"%PDF-1.7\n%%EOF\n").unwrap();
    let source = local_source(&root, path);
    let dst = root.join("selection.png");
    let copy = root.join("other.pdf");
    fs::copy(&source.destination, &copy).unwrap();
    fs::rename(&copy, &source.destination).unwrap();
    let error = source.grant.recheck().unwrap_err();
    assert_eq!(error.code, "revision");
    assert!(matches!(
        export(&source, &dst, Format::Png, &[1]),
        Outcome::Warning(message) if message.detail.as_ref().is_some_and(|d|d.ends_with(&error.message))
    ));
    let german = Strings::new(crate::shell::catalog::language("de"));
    let result = export_in(&source, &dst, Format::Png, &[1], &german);
    assert!(
        matches!(result,Outcome::Warning(message) if message.line==german.text("errors.export.documentChanged") && message.detail.as_ref().is_some_and(|d|d.ends_with(&error.message)) && message.receipt_text()==format!("{} · {}",german.text("errors.export.images"),error.message)),
        "localized primary must not contain diagnostics"
    );
    assert!(!dst.exists());
    let word = docx::Request {
        source,
        pages: None,
        reviewed: Default::default(),
        fallback_rtl: false,
    };
    let strings = Strings::default();
    let export_word = |name| {
        word.choose(&root.join(name), &strings)
            .and_then(|chosen| word.run(chosen, &Stop::default(), &strings, &|_, _| {}))
            .unwrap_err()
    };
    assert_eq!(
        export_word("selection.docx").line,
        strings.text("errors.export.documentChanged")
    );
    let stale = export_word("selection.docx");
    assert!(
        stale
            .detail
            .as_ref()
            .is_some_and(|d| d.ends_with(&error.message))
    );
    assert_eq!(
        stale.receipt_text(),
        strings.text("errors.save.documentChanged")
    );
    let wrong = export_word("wrong.pdf");
    assert!(wrong.line.contains(".docx"));
    assert!(wrong.detail.is_none());
    assert!(!root.join("selection.docx").exists() && !root.join("wrong.pdf").exists());
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn first_unsaved_note_is_in_the_image_without_saving_the_pdf() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut source = fixture_source(&root, "release/packaged-core-smoke.pdf");
    let path = &source.destination;
    let original = fs::read(path).unwrap();
    let page = PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let mut edits = PilotEdit::new(path.clone(), Some(source.store.clone()));
    edits
        .import(
            PilotEdit::read_annotations(path).unwrap(),
            &engine::file_revision(path).unwrap(),
        )
        .unwrap();
    let mut draft = NoteDraft::new(0, page, [72., 80., 192., 118.], 18.).unwrap();
    draft.text = "Pending".into();
    edits
        .accept_note(edits.prepare_note(draft, page)().unwrap())
        .unwrap();
    let plain = root.join("plain.png");
    let dirty = root.join("dirty.png");
    saved(export(&source, &plain, Format::Png, &[1]));
    source.edits = Some(edits.output_edits(Arc::from([page; 2])));
    saved(export(&source, &dirty, Format::Png, &[1]));
    let a = image::open(plain).unwrap().to_rgb8();
    let b = image::open(dirty).unwrap().to_rgb8();
    assert_eq!(a.dimensions(), b.dimensions());
    let mut changed = 0;
    for (x, y, pixel) in a.enumerate_pixels() {
        if b.get_pixel(x, y) != pixel {
            changed += 1;
            let px = x * 612 / a.width();
            let py = 792 - y * 792 / a.height();
            assert!(
                (69..=195).contains(&px) && (77..=121).contains(&py),
                "{px} {py}"
            );
        }
    }
    assert!(changed > 50);
    assert_eq!(fs::read(path).unwrap(), original);
    assert!(edits.dirty() && edits.can_undo());
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn conversion_keeps_the_text_and_requires_the_granted_component_versions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let searchable = fixture_source(&root, "djvu/sources/searchable-mixed-dpi.djvu");
    let out = root.join("text.pdf");
    let (paths, text_lost) = saved(export(&searchable, &out, Format::Pdf, &[1, 2]));
    // The second page has no text, which is nothing lost.
    assert!(text_lost.is_empty());
    match crate::ocr::catalog::read_page(&out, 1).unwrap() {
        crate::ocr::catalog::Read::Page(page) => assert_eq!(page.text.trim(), "djvuwin"),
        _ => panic!("the converted page has no text"),
    }
    let marked = fixture_source(&root, "djvu/sources/search-marker.djvu").destination;
    let mut bytes = fs::read(&marked).unwrap();
    let at = bytes.windows(4).position(|id| id == b"TXTz").unwrap();
    // Read as plain text, the packed bytes claim far more than they hold.
    bytes[at + 3] = b'a';
    fs::write(&marked, bytes).unwrap();
    let mut damaged = local_source(&root, marked);
    damaged.total = 1;
    let lost = root.join("lost.pdf");
    let (_, text_lost) = saved(export(&damaged, &lost, Format::Pdf, &[1]));
    assert_eq!(text_lost, [1]);
    assert_eq!(paths, std::slice::from_ref(&out));
    assert_eq!(engine::read_page_sizes(&out).unwrap().page_count, 2);
    let mut indirect = fixture_source(&root, "djvu/sources/indirect/index.djvu");
    let components = ["low-dpi.djvu", "high-dpi.djvu"].map(|name| {
        let path = root.join(name);
        let original = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/djvu/sources/indirect")
            .join(name);
        fs::copy(original, &path).unwrap();
        let fact = witness::path_fact(&path).unwrap().unwrap();
        (
            ComponentGrant {
                name: name.into(),
                path,
            },
            fact,
        )
    });
    let image = root.join("indirect.jpeg");
    assert!(matches!(
        export(&indirect, &image, Format::Png, &[1]),
        Outcome::Warning(_)
    ));
    assert!(!image.exists());
    indirect.components = Some(Arc::from(components));
    saved(export(&indirect, &image, Format::Png, &[1]));
    assert!(image::open(&image).is_ok());
    let old = fs::read(&image).unwrap();
    fs::write(root.join("low-dpi.djvu"), b"replacement").unwrap();
    assert!(matches!(
        export(&indirect, &image, Format::Png, &[1]),
        Outcome::Warning(_)
    ));
    assert_eq!(fs::read(image).unwrap(), old);
}

#[test]
fn chosen_cloud_destination_distinguishes_recall_from_permission_and_space() {
    use crate::store::drill::testing;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("source.pdf");
    fs::write(&path, b"%PDF-1.7\n%%EOF\n").unwrap();
    let source = local_source(&root, path);
    let destination = root.join("copy.pdf");
    fs::write(&destination, b"original").unwrap();
    let _placeholder = crate::application::online::FakeOnline::mark(&destination);
    let strings = Strings::default();
    for (kind, key) in [
        (io::ErrorKind::TimedOut, "errors.file.onlineOnly"),
        (
            io::ErrorKind::PermissionDenied,
            "errors.export.permissionDenied",
        ),
        (io::ErrorKind::StorageFull, "errors.disk.full"),
    ] {
        testing::on("export-chosen", move || Err(kind.into()));
        let copy =
            pdf_copy::PdfCopy::select(destination.clone(), &[], source.store.root(), &strings);
        let chosen = request(Format::Pdf, &[1]).choose(&source, &destination, &strings);
        testing::clear();
        assert_eq!(copy.err().unwrap().message, strings.text(key));
        assert_eq!(chosen.err().unwrap().line, strings.text(key));
    }
    assert_eq!(fs::read(&destination).unwrap(), b"original");
}

#[test]
fn a_stopped_extraction_writes_nothing() {
    let root = crate::store::testing::scratch("extract-stopped");
    let source = root.join("book.pdf");
    let chosen = root.join("chosen.pdf");
    fs::write(&source, b"%PDF-1.7\n%%EOF\n").unwrap();
    fs::write(&chosen, b"older copy").unwrap();
    let stop = Stop::default();
    stop.stop();
    let source = local_source(&root, source);
    let copy = source
        .choose_copy(chosen.clone(), &Default::default())
        .unwrap();
    let error = source
        .extract(
            vec![0],
            crate::output::ExtractOptions::default(),
            copy,
            &Default::default(),
            &stop,
        )
        .unwrap_err();
    assert_eq!(error.code, "cancelled");
    assert_eq!(fs::read(&chosen).unwrap(), b"older copy");
    let _ = fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn output_jobs_report_document_display_name_while_keeping_anonymous_snapshot_inputs() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::{TcpListener, TcpStream},
        os::unix::fs::PermissionsExt,
        thread,
        time::Duration,
    };

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let scratch_root = root.join("jobs");
    fs::create_dir_all(&scratch_root).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let engine = root.join("fake-output-engine");
    let engine_tmp = root.join("fake-output-engine.tmp");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, socket, sys
req = json.loads(sys.stdin.readline())
scratch = req["scratch"]
kind = req["job"]["kind"]
opts = req["job"]["options"]
sys.stdout.write(json.dumps({{"type": "progress", "completed": 1, "total": 2}}) + "\n")
sys.stdout.flush()
with socket.create_connection(("127.0.0.1", {port}), timeout=15.0) as sock:
    sock.sendall(b"JOB\n")
    sock.shutdown(socket.SHUT_WR)
    sock.recv(1)
output = None
report = {{}}
if kind == "image-export":
    with open(os.path.join(scratch, "output"), "wb") as f:
        f.write(b"PNG!")
    output = "output"
    report = {{"files": [{{"suffix": "", "length": 4, "offset": 0}}]}}
elif kind == "djvu-to-pdf":
    with open(os.path.join(scratch, "output"), "wb") as f:
        f.write(b"%PDF-1.7\n0123456789\n")
    output = "output"
    report = {{"pageCount": len(opts["pageNumbers"]), "sourceTextLostPages": []}}
elif kind == "pdf-structure":
    with open(os.path.join(scratch, "output"), "wb") as f:
        f.write(b"%PDF-1.7\n\n")
    output = "output"
    report = {{}}
elif kind == "pdf-operation":
    op = opts["operation"]
    if op == "extractPages":
        with open(os.path.join(scratch, "output"), "wb") as f:
            f.write(b"%PDF-1.7\next")
        output = "output"
        report = {{"pageCount": len(opts["pages"])}}
    elif op == "printLayoutFile":
        with open(os.path.join(scratch, "output"), "wb") as f:
            f.write(b"%PDF-1.7\nprint")
        output = "output"
        report = {{"pageCount": 1, "bytes": 14, "data": {{"omittedAnnotationCount": 0, "warnings": []}}}}
elif kind == "djvu-read":
    op = opts["task"]["op"]
    if op == "doc-info":
        report = {{"value": {{"pageCount": 2, "sourceDpi": 300, "hasOutline": True}}}}
    elif op == "outline":
        report = {{"value": []}}
    elif op == "page-sizes":
        report = {{"value": [{{"width": 1000, "height": 1500, "dpi": 300}}, {{"width": 1000, "height": 1500, "dpi": 300}}]}}
    elif op == "page-info":
        report = {{"value": {{"width": 1000, "height": 1500}}}}
sys.stdout.write(json.dumps({{"type": "result", "result": {{"output": output, "kind": kind, "report": report}}}}) + "\n")
sys.stdout.flush()
"#,
    );
    fs::write(&engine_tmp, script).unwrap();
    fs::set_permissions(&engine_tmp, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&engine_tmp, &engine).unwrap();

    let supervisor = jobs::Supervisor::new(jobs::Config {
        engine,
        root: scratch_root.clone(),
        max_running: 1,
        inactivity_timeout: Duration::from_secs(30),
    });

    type ObservedJob = (String, Option<String>, Option<String>);
    let observe_run = |env: TestEnv, work: Box<dyn FnOnce() + Send>| -> Vec<ObservedJob> {
        let sup = env.supervisor.clone();
        struct DoneSignal(u16);
        impl Drop for DoneSignal {
            fn drop(&mut self) {
                if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", self.0)) {
                    let _ = stream.write_all(b"DONE\n");
                }
            }
        }
        let handle = thread::spawn(move || {
            let _done = DoneSignal(port);
            with_test_env(env, work);
        });
        let mut observed = Vec::new();
        loop {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            if line.trim() == "DONE" {
                break;
            }
            assert_eq!(line.trim(), "JOB");
            let active = sup.active_jobs();
            assert_eq!(active.len(), 1, "expected one active job, got {active:?}");
            let job = &active[0];
            let input_name = job
                .input
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned());
            observed.push((job.kind.clone(), job.display_name.clone(), input_name));
            drop(stream);
        }
        handle.join().unwrap();
        assert!(sup.active_jobs().is_empty());
        observed
    };

    let djvu_path = root.join("archive.djvu");
    let pdf_path = root.join("brochure.pdf");
    fs::write(&djvu_path, b"AT&TFORM\x00\x00\x00\x04DJVU").unwrap();
    fs::write(&pdf_path, b"%PDF-1.7\n%%EOF\n").unwrap();

    // 1. DjVu-to-PDF export + post-export lossless optimize (`pdf-structure`).
    let djvu_source = local_source(&root, djvu_path.clone());
    let pdf_export_out = root.join("converted.pdf");
    let observed = observe_run(
        TestEnv {
            supervisor: supervisor.clone(),
            scratch_root: scratch_root.clone(),
            input_pages: 2,
            output_pages: 2,
        },
        Box::new(move || {
            let (paths, _) = saved(export(&djvu_source, &pdf_export_out, Format::Pdf, &[1, 2]));
            assert_eq!(paths, vec![pdf_export_out]);
        }),
    );
    assert_eq!(
        observed,
        vec![
            (
                "djvu-to-pdf".into(),
                Some("archive.djvu".into()),
                Some("input.djvu".into()),
            ),
            (
                "pdf-structure".into(),
                Some("archive.djvu".into()),
                Some("output".into()),
            ),
        ]
    );

    // 2. Image export (`image-export`).
    let pdf_source = local_source(&root, pdf_path.clone());
    let png_out = root.join("page.png");
    let observed = observe_run(
        TestEnv {
            supervisor: supervisor.clone(),
            scratch_root: scratch_root.clone(),
            input_pages: 2,
            output_pages: 1,
        },
        Box::new(move || {
            let (paths, _) = saved(export(&pdf_source, &png_out, Format::Png, &[1]));
            assert_eq!(paths, vec![png_out]);
        }),
    );
    assert_eq!(
        observed,
        vec![(
            "image-export".into(),
            Some("brochure.pdf".into()),
            Some("input.pdf".into()),
        )]
    );

    // 3. Extract pages (`pdf-operation` / `extractPages`).
    let pdf_source = local_source(&root, pdf_path.clone());
    let extracted_out = root.join("extracted.pdf");
    let observed = observe_run(
        TestEnv {
            supervisor: supervisor.clone(),
            scratch_root: scratch_root.clone(),
            input_pages: 2,
            output_pages: 1,
        },
        Box::new(move || {
            let copy = pdf_source
                .choose_copy(extracted_out.clone(), &Strings::default())
                .unwrap();
            let written = pdf_source
                .extract(
                    vec![0],
                    ExtractOptions::default(),
                    copy,
                    &Strings::default(),
                    &Stop::default(),
                )
                .unwrap();
            assert_eq!(written.path, extracted_out);
        }),
    );
    assert_eq!(
        observed,
        vec![(
            "pdf-operation".into(),
            Some("brochure.pdf".into()),
            Some("input.pdf".into()),
        )]
    );

    // 4. Print preparation for PDF subset (`extractPages` + `printLayoutFile`) and DjVu (`djvu-to-pdf` + `printLayoutFile`).
    let pdf_source = local_source(&root, pdf_path);
    let observed = observe_run(
        TestEnv {
            supervisor: supervisor.clone(),
            scratch_root: scratch_root.clone(),
            input_pages: 2,
            output_pages: 1,
        },
        Box::new(move || {
            let prepared = Print::default()
                .prepare(&pdf_source, vec![1], &Stop::default(), &mut |_, _| {})
                .unwrap();
            assert_eq!(prepared.sheets, 1);
        }),
    );
    assert_eq!(
        observed,
        vec![
            (
                "pdf-operation".into(),
                Some("brochure.pdf".into()),
                Some("input.pdf".into()),
            ),
            (
                "pdf-operation".into(),
                Some("brochure.pdf".into()),
                Some("output".into()),
            ),
        ]
    );

    let djvu_source = local_source(&root, djvu_path.clone());
    let observed = observe_run(
        TestEnv {
            supervisor: supervisor.clone(),
            scratch_root: scratch_root.clone(),
            input_pages: 2,
            output_pages: 1,
        },
        Box::new(move || {
            let prepared = Print::default()
                .prepare(&djvu_source, vec![1], &Stop::default(), &mut |_, _| {})
                .unwrap();
            assert_eq!(prepared.sheets, 1);
        }),
    );
    assert_eq!(
        observed,
        vec![
            (
                "djvu-to-pdf".into(),
                Some("archive.djvu".into()),
                Some("input.djvu".into()),
            ),
            (
                "pdf-operation".into(),
                Some("archive.djvu".into()),
                Some("output".into()),
            ),
        ]
    );

    // 5. DjVu convert dialog info (`djvu-read`) and size estimates (`djvu-read` + `djvu-to-pdf`).
    let djvu_source = local_source(&root, djvu_path);
    let observed = observe_run(
        TestEnv {
            supervisor,
            scratch_root,
            input_pages: 2,
            output_pages: 1,
        },
        Box::new(move || {
            let info = djvu_convert::load_info(&djvu_source, &Stop::default()).unwrap();
            assert_eq!(info.page_count, 2);
            let mut no_sizes = info.clone();
            no_sizes.page_sizes = None;
            let estimates =
                djvu_convert::estimate_sizes(&djvu_source, &no_sizes, &Stop::default()).unwrap();
            assert_eq!(estimates.len(), 3);
        }),
    );
    assert_eq!(
        observed,
        vec![
            (
                "djvu-read".into(),
                Some("archive.djvu".into()),
                Some("input.djvu".into()),
            ),
            (
                "djvu-read".into(),
                Some("archive.djvu".into()),
                Some("input.djvu".into()),
            ),
            (
                "djvu-read".into(),
                Some("archive.djvu".into()),
                Some("input.djvu".into()),
            ),
            (
                "djvu-read".into(),
                Some("archive.djvu".into()),
                Some("input.djvu".into()),
            ),
            (
                "djvu-to-pdf".into(),
                Some("archive.djvu".into()),
                Some("input.djvu".into()),
            ),
            (
                "djvu-to-pdf".into(),
                Some("archive.djvu".into()),
                Some("input.djvu".into()),
            ),
            (
                "djvu-to-pdf".into(),
                Some("archive.djvu".into()),
                Some("input.djvu".into()),
            ),
        ]
    );
}

/// A document that was never saved has only a name.
#[test]
fn a_document_without_a_folder_is_proposed_the_readers_documents() {
    let (new, documents) = (Path::new("new-document.pdf"), PathBuf::from("Documents"));
    assert_eq!(folder_or(new, || Some(documents.clone())), documents);
    let saved = Path::new("work").join("Book.pdf");
    // Where the document has a folder nothing asks for the reader's, which can be on a drive that is away.
    assert_eq!(folder_or(&saved, || unreachable!()), Path::new("work"));
    let reader = dirs::document_dir().or_else(dirs::home_dir);
    assert_eq!(folder(new), reader.unwrap_or_else(|| PathBuf::from(".")));
}

#[test]
fn export_names_the_document_and_selected_source_page_without_the_snapshot_path() {
    let root = Path::new("private-folder");
    let path = root.join("chapter.pdf");
    let strings = Strings::new(crate::shell::catalog::language("en"));
    let warning = request(Format::MultipageTiff, &[2]).failed(
        Error::new("damaged-image", "[page=2] short image stream"),
        &strings,
        &path,
    );
    assert!(warning.line.contains("chapter.pdf\u{2069} (Page 2)"));
    assert!(!warning.line.contains("short image stream"));
    assert!(!warning.line.contains(root.to_str().unwrap()));
    assert!(!warning.receipt_text().contains("chapter.pdf"));
    assert!(warning.detail.unwrap().ends_with("short image stream"));
}
