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

pub(crate) fn fixture_source(root: &Path, name: &str) -> Source {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures")
        .join(name);
    let destination = root.join(fixture.file_name().unwrap());
    fs::copy(&fixture, &destination).unwrap();
    local_source(root, destination)
}

pub(crate) fn local_source(root: &Path, destination: PathBuf) -> Source {
    let components = (destination.extension() == Some("djvu".as_ref())).then(Arc::default);
    Source {
        preview: None,
        originals: Vec::new(),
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
        Ok(chosen) => request.run(
            source.clone(),
            chosen,
            &Stop::default(),
            strings,
            &mut |_, _| {},
        ),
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
    assert_eq!(paths.len(), 1);
    assert_eq!(
        paths[0].canonicalize().unwrap(),
        out.canonicalize().unwrap()
    );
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
        .choose_copy(
            std::time::SystemTime::now(),
            chosen.clone(),
            &Default::default(),
        )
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
fn snapshot_requires_grant_and_lease_of_the_same_working_revision() {
    use crate::store::directory::{DocumentDirectory, Init, Name, Source as DirSource};
    use crate::viewport::{Opened, Readers};

    let root = crate::store::testing::scratch("snapshot-grant-lease");
    let original_path = root.join("Book.pdf");
    let original_bytes = b"%PDF-1.4\n% original\n";
    let working_bytes = b"%PDF-1.4\n% working-copy\n";
    fs::write(&original_path, original_bytes).unwrap();
    let store = Store::open(&root.join("store")).unwrap();
    let directory = DocumentDirectory::create(
        &store,
        Name::File("Book.pdf"),
        None,
        Init::Source {
            source: DirSource::Bytes(working_bytes),
            imported: false,
            open_only: false,
            destination: None,
        },
    )
    .unwrap();
    let lease = Arc::new(directory.lease_current().expect("working revision lease"));
    let working_grant = Grant::acquire(lease.path.clone()).unwrap();
    let original_grant = Grant::acquire(original_path.clone()).unwrap();

    // Matching grant and lease from the same revision produce an exact snapshot.
    let matching = Source {
        preview: None,
        originals: Vec::new(),
        grant: working_grant.clone(),
        destination: original_path.clone(),
        lease: Some(lease.clone()),
        edits: None,
        components: None,
        total: 1,
        owner: 1,
        store: store.clone(),
    };
    assert_eq!(matching.snapshot_bytes_for_test().unwrap(), working_bytes);

    // Joining an older grant with a different working lease is refused.
    let mismatched = Source {
        preview: None,
        originals: Vec::new(),
        grant: original_grant.clone(),
        destination: original_path,
        lease: Some(lease.clone()),
        edits: None,
        components: None,
        total: 1,
        owner: 1,
        store,
    };
    assert_eq!(
        mismatched.snapshot_bytes_for_test().unwrap_err().code,
        "revision"
    );

    // Opened itself refuses to bind a grant to a lease of another path, and preserves a matching one.
    let readers = Readers::default();
    let page = PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let _inert = readers.inert_pdf(lease.path.clone(), page);
    let reopened = Opened::from_grant(working_grant, None, readers.clone(), Some(lease.clone()))
        .expect("matching lease opens");
    assert_eq!(reopened.lease().map(|held| &held.path), Some(&lease.path));
    assert_eq!(
        Opened::from_grant(original_grant, None, readers, Some(lease))
            .err()
            .unwrap()
            .code,
        "revision"
    );

    let _ = fs::remove_dir_all(root);
}

pub(crate) fn pdf_with_attachments_and_metadata() -> Vec<u8> {
    two_page_pdf(7, "")
}

pub(super) fn two_page_pdf(stream: u32, second: &str) -> Vec<u8> {
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    let embedded = "SECRET_ATTACHMENT_DESKTOP_3578";
    let xmp = "<x:xmpmeta>SECRET_XMP_DESKTOP_3578</x:xmpmeta>";
    let objects = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R /Names 5 0 R /AF [6 0 R] /Metadata 8 0 R >>\nendobj\n"
                .to_owned(),
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] >>\nendobj\n"
                .to_owned(),
            "3 0 obj\n<< /Type /Page /Parent 2 0 R >>\nendobj\n".to_owned(),
            format!("4 0 obj\n<< /Type /Page /Parent 2 0 R {second} >>\nendobj\n"),
            "5 0 obj\n<< /EmbeddedFiles << /Names [(note.txt) 6 0 R] >> >>\nendobj\n".to_owned(),
            format!("6 0 obj\n<< /Type /Filespec /F (note.txt) /EF << /F {stream} 0 R >> >>\nendobj\n"),
            format!(
                "7 0 obj\n<< /Type /EmbeddedFile /Length {} >>\nstream\n{embedded}\nendstream\nendobj\n",
                embedded.len()
            ),
            format!(
                "8 0 obj\n<< /Type /Metadata /Subtype /XML /Length {} >>\nstream\n{xmp}\nendstream\nendobj\n",
                xmp.len()
            ),
            "9 0 obj\n<< /Title (Secret Title) /Author (Secret Author) >>\nendobj\n".to_owned(),
        ];
    for obj in &objects {
        offsets.push(pdf.len());
        pdf.push_str(obj);
    }
    let xref = pdf.len();
    pdf.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        objects.len() + 1
    ));
    for offset in offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R /Info 9 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    ));
    pdf.into_bytes()
}
#[test]
fn conversion_reports_keep_sparse_source_numbers_and_limits_through_publication() {
    let export = request(Format::Pdf, &[3, 19]);
    let report = json!({"pageCount":2, "sourceTextNotPreserved":true, "sourceTextLostPages":[19],
        "dpiClamped":{"requestedDpi":600,"usedDpi":300,"pageCount":1}});
    let result = export.conversion_report(&report).unwrap().published(
        Ok(vec!["converted.pdf".into()]),
        &Stop::default(),
        &Strings::default(),
    );
    let Outcome::Saved {
        text_lost,
        dpi_clamped,
        ..
    } = result
    else {
        panic!("missing saved copy")
    };
    assert_eq!(text_lost, [19]);
    assert_eq!(dpi_clamped, Some((600, 300, 1)));
    for lost in [Value::Null, json!([2]), json!([19, 19]), json!([])] {
        let mut bad = report.clone();
        bad["sourceTextLostPages"] = lost;
        assert!(export.conversion_report(&bad).is_err());
    }
}

#[test]
fn all_pages_with_either_omission_still_require_extraction() {
    for (include_attachments, include_metadata) in
        [(false, true), (true, false), (false, false), (true, true)]
    {
        let options = ExtractOptions {
            include_attachments,
            include_metadata,
        };
        assert!(options.requires_extraction(1, 2));
        assert_eq!(
            options.requires_extraction(2, 2),
            !(include_attachments && include_metadata)
        );
    }
}

#[test]
fn protected_copy_refuses_the_moved_original_and_its_remaining_link() {
    for link in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("original.pdf");
        let moved = root.join("moved.pdf");
        let working = root.join("working.pdf");
        fs::write(&path, b"%PDF-1.7 protected original").unwrap();
        fs::write(&working, b"%PDF-1.7 working").unwrap();
        let mut source = local_source(&root, working);
        source.destination = path.clone();
        source.originals.push(crate::workspace::document::Original {
            protected_pdf: true,
            path: path.clone(),
            version: crate::store::witness::path_fact(&path).unwrap(),
        });
        if link {
            fs::hard_link(&path, &moved).unwrap();
            fs::remove_file(&path).unwrap();
        } else {
            fs::rename(&path, &moved).unwrap();
        }
        fs::write(&path, b"new document").unwrap();
        let strings = Strings::default();
        let image = root.join("renamed.png");
        fs::hard_link(&moved, &image).unwrap();
        assert!(
            request(Format::Png, &[1])
                .choose(&source, &image, &strings)
                .is_err()
        );
        assert!(
            source
                .choose_copy(
                    std::time::SystemTime::now(),
                    root.join("other.pdf"),
                    &strings
                )
                .is_ok()
        );
        assert!(
            source
                .choose_copy(std::time::SystemTime::now(), moved, &strings)
                .is_err(),
            "accepted the protected original, link={link}"
        );
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn cancelling_the_signature_probe_stops_the_engine_before_its_answer() {
    use crate::engine::watch::{self, Seen};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let source = fixture_source(&root, "release/packaged-core-smoke.pdf");
    let strings = Strings::default();
    let target = root.join("copy.pdf");
    let copy = source
        .choose_copy(std::time::SystemTime::now(), target.clone(), &strings)
        .unwrap();
    let stop = Stop::default();
    let trigger = stop.clone();
    let answered = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = answered.clone();
    watch::set(Some(Box::new(move |event| match event {
        Seen::Started(name) if name.ends_with(" conformance") => trigger.stop(),
        Seen::Answered if trigger.stopped() => seen.set(true),
        _ => {}
    })));
    let result = source.extract(vec![0], Default::default(), copy, &strings, &stop);
    watch::set(None);
    assert!(stop.stopped());
    assert_eq!(result.unwrap_err().code, "cancelled");
    assert!(!target.exists());
    assert!(
        !answered.get(),
        "the stopped probe ran through to its reply"
    );
}

#[test]
fn installed_conversion_keeps_page_and_dpi_notices_beside_the_retained_file() {
    use crate::store::kept_notices::{KeptCause, KeptOriginal};

    let strings = Strings::default();
    let notice = KeptOriginal::new(
        Path::new("out.pdf"),
        "retained.pdf".into(),
        KeptCause::OtherProgram,
    );
    let kept = publication::Kept::from_notice(notice, None, true);
    let stop = Stop::default();
    stop.stop();
    let result = ConversionReport {
        text_lost: vec![19],
        dpi_clamped: Some((600, 300, 1)),
        ..Default::default()
    }
    .published(
        Err(publication::Failure::Kept(
            io::Error::other("retained"),
            vec![kept],
        )),
        &stop,
        &strings,
    );
    let Outcome::Warning(notice) = result else {
        panic!("missing notice")
    };
    for part in ["retained.pdf", "19", "600", "300"] {
        assert!(notice.line.contains(part), "{}", notice.line);
    }
}

#[test]
fn successive_previews_share_one_private_file_and_release_it_on_close() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("source.pdf");
    fs::write(&path, pdf_with_attachments_and_metadata()).unwrap();
    let source = local_source(&root, path.clone());
    let frozen = PreviewSource::default();
    let stop = Stop::default();
    let first = frozen.read(source.clone(), &stop).unwrap().1.inputs[0].clone();
    assert_ne!(first, path);
    assert_eq!(
        frozen.read(source.clone(), &stop).unwrap().1.inputs[0],
        first
    );
    assert_eq!(fs::read(&first).unwrap(), fs::read(&path).unwrap());
    fs::write(&path, b"replacement").unwrap();
    assert!(frozen.read(source.clone(), &stop).is_err());
    drop(frozen);
    jobs::cleanup_done();
    assert!(!first.exists());
}

#[test]
fn handing_over_an_unchanged_preview_uses_only_one_copy() {
    use crate::store::drill::testing;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("source.pdf");
    fs::write(&path, pdf_with_attachments_and_metadata()).unwrap();
    let mut source = local_source(&root, path);
    let stop = Stop::default();
    let mut preview = PreviewSource::default();
    let copies = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = copies.clone();
    testing::on("copy-new-checked", move || {
        count.set(count.get() + 1);
        Ok(())
    });
    let path = preview.read(source.clone(), &stop).unwrap().1.inputs[0].clone();
    preview.hand_over(&mut source);
    let (source, input) = source.layout_input(&stop).unwrap();
    testing::clear();
    assert_eq!(copies.get(), 1);
    assert_eq!(input.inputs[0], path);
    drop(input);
    drop(source);
    jobs::cleanup_done();
    assert!(
        !path.exists(),
        "the preview still held the transferred file"
    );
}

#[test]
fn cancelling_a_snapshot_stops_at_the_next_copy_block() {
    use crate::store::drill::testing;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("large.pdf");
    fs::File::create_new(&path)
        .unwrap()
        .set_len(2 << 20)
        .unwrap();
    let source = local_source(&root, path);
    let stop = Stop::default();
    let trigger = stop.clone();
    let pieces = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = pieces.clone();
    crate::store::fsio::NO_CLONE.set(true);
    testing::on("piece-copied", move || {
        count.set(count.get() + 1);
        trigger.stop();
        Ok(())
    });
    let preview = PreviewSource::default();
    let result = preview.read(source.clone(), &stop);
    testing::clear();
    crate::store::fsio::NO_CLONE.set(false);
    assert!(result.is_err());
    assert_eq!(pieces.get(), 1);
    preview.read(source, &Stop::default()).unwrap();
}

#[test]
fn an_indirect_preview_rechecks_its_components_for_save_and_print() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let index = root.join("index.djvu");
    let path = root.join("sheet.djvu");
    fs::write(&index, b"index").unwrap();
    fs::write(&path, b"original").unwrap();
    let mut source = local_source(&root, index);
    let grant = ComponentGrant {
        name: "sheet.djvu".into(),
        path: path.clone(),
    };
    source.components = Some(Arc::from([(
        grant,
        witness::path_fact(&path).unwrap().unwrap(),
    )]));
    let mut preview = PreviewSource::default();
    let stop = Stop::default();
    preview.read(source.clone(), &stop).unwrap();
    fs::write(path, b"replacement").unwrap();
    assert!(preview.read(source.clone(), &stop).is_err());
    preview.hand_over(&mut source);
    assert!(source.layout_input(&stop).is_err());
}

#[test]
fn two_preview_readers_on_a_slow_source_make_one_copy() {
    use crate::store::drill::testing;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("source.pdf");
    fs::write(&path, pdf_with_attachments_and_metadata()).unwrap();
    let one = local_source(&root, path.clone());
    let two = local_source(&root, path);
    let preview = PreviewSource::default();
    let other = preview.clone();
    let copies = Arc::new(AtomicUsize::new(0));
    let a = copies.clone();
    let b = copies.clone();
    let (entered, started) = mpsc::channel();
    let (release, held) = mpsc::channel();
    std::thread::scope(|scope| {
        let first = scope.spawn(move || {
            testing::on("copy-new-checked", move || {
                a.fetch_add(1, Ordering::SeqCst);
                entered.send(()).unwrap();
                let _ = held.recv_timeout(std::time::Duration::from_millis(500));
                Ok(())
            });
            preview.read(one, &Stop::default()).unwrap().1
        });
        started
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let second = scope.spawn(move || {
            testing::on("copy-new-checked", move || {
                b.fetch_add(1, Ordering::SeqCst);
                let _ = release.send(());
                Ok(())
            });
            other.read(two, &Stop::default()).unwrap().1
        });
        assert_eq!(first.join().unwrap().inputs, second.join().unwrap().inputs);
    });
    assert_eq!(copies.load(Ordering::SeqCst), 1);
}

impl snapshot::Snapshot {
    pub(crate) fn preview_path_for_test(&self) -> PathBuf {
        self.inputs[0].clone()
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn export_unreadable_text_is_distinct_from_a_blank_page() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let reference = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/electron/interop/print-semitic/reference.pdf"),
    )
    .unwrap();
    // Keep only the unmapped run, dropping the three mapped letters without moving the xref.
    let tail = b"8 0 R 9 0 R 10 0 R";
    let start = reference
        .windows(tail.len())
        .position(|w| w == tail)
        .unwrap();
    let mut unmapped = reference;
    unmapped[start..start + tail.len()].fill(b' ');
    let target = root.join("old.docx");
    fs::write(&target, b"previous").unwrap();
    let strings = Strings::default();
    for (name, bytes) in [
        ("blank.pdf", crate::whiteboard::build_blank_pdf(1)),
        ("unmapped.pdf", unmapped),
    ] {
        let path = root.join(name);
        fs::write(&path, bytes).unwrap();
        let word = docx::Request {
            source: local_source(&root, path),
            pages: Some(vec![1]),
            reviewed: Default::default(),
            fallback_rtl: false,
        };
        let chosen = word.choose(&target, &strings).unwrap();
        let outcome = word.run(chosen, &Stop::default(), &strings, &|_, _| {});
        assert_eq!(fs::read(&target).unwrap(), b"previous");
        if name == "blank.pdf" {
            assert_eq!(outcome.unwrap(), docx::Outcome::NoText);
        } else {
            assert_eq!(
                outcome.unwrap_err().line,
                strings
                    .text("errors.copy.unreadable")
                    .replace("{count}", "1")
            );
        }
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn export_stop_during_word_visibility() {
    stop_on_start(
        "release/packaged-core-smoke.pdf",
        "pdf-operation ocrTextVisibility",
    );
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn export_stop_during_word_text_read() {
    stop_on_start("release/packaged-core-smoke.pdf", "search");
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn export_stop_during_djvu_page_verification() {
    stop_on_start("djvu/sources/mixed-dpi.djvu", "pdf-operation readPageSizes");
}

fn stop_on_start(fixture: &str, operation: &'static str) {
    use crate::engine::watch::{self, Seen};
    use std::{cell::RefCell, rc::Rc};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = fixture_source(&root, fixture);
    let stop = Stop::default();
    let cancel = stop.clone();
    let events = Rc::new(RefCell::new(Vec::new()));
    let seen = events.clone();
    watch::set(Some(Box::new(move |event| {
        if event == Seen::Started(operation.into()) {
            cancel.stop();
        }
        seen.borrow_mut().push(event);
    })));
    let strings = Strings::default();
    let target = root.join(if source.components.is_some() {
        "out.pdf"
    } else {
        "out.docx"
    });
    fs::write(&target, b"previous").unwrap();
    if source.components.is_some() {
        let export = request(Format::Pdf, &[1]);
        let chosen = export.choose(&source, &target, &strings).unwrap();
        let result = export.run(source, chosen, &stop, &strings, &mut |_, _| {});
        assert!(matches!(result, Outcome::Cancelled));
    } else {
        let word = docx::Request {
            source,
            pages: Some(vec![1]),
            reviewed: Default::default(),
            fallback_rtl: false,
        };
        let chosen = word.choose(&target, &strings).unwrap();
        assert_eq!(
            word.run(chosen, &stop, &strings, &|_, _| {}).unwrap(),
            docx::Outcome::Cancelled
        );
    }
    watch::set(None);
    assert!(stop.stopped(), "{operation}");
    assert_eq!(fs::read(&target).unwrap(), b"previous");
    assert_eq!(
        events.borrow().last(),
        Some(&Seen::Started(operation.into()))
    );
}

#[test]
fn layout_save_answers_when_the_preview_drive_stops_responding() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("book.pdf");
    fs::write(&path, pdf_with_attachments_and_metadata()).unwrap();
    let stop = Stop::default();
    let mut preview = PreviewSource::default();
    let (mut source, _) = preview
        .read(local_source(&root, path.clone()), &stop)
        .unwrap();
    preview.hand_over(&mut source);
    let dest = root.join("saved.pdf");
    let strings = Strings::default();
    let copy = source
        .choose_copy(std::time::SystemTime::now(), dest.clone(), &strings)
        .unwrap();
    let drive = crate::store::reach::drills::Dead::new(&path);
    let outcome = request(Format::Pdf, &[1, 2]).run(
        source,
        Chosen::Layout(copy, PdfLayout::default()),
        &stop,
        &strings,
        &mut |_, _| {},
    );
    drive.answer();
    assert!(
        matches!(outcome, Outcome::Warning(note) if note.line == "Print source stopped responding")
    );
    assert!(!dest.exists());
}
