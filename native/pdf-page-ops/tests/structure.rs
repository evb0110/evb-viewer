#[path = "../../test-support/external_tool.rs"]
mod external_tool;
#[path = "support/requests.rs"]
mod requests;

use evb_pdf_page_ops::structure::{execute, Operation, Rotation, Selection};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Oracle {
    dir: PathBuf,
    qpdf: PathBuf,
    pdftoppm: PathBuf,
}

impl Drop for Oracle {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Oracle {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("evb-structure-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self {
            dir,
            qpdf: external_tool::tool_path("QPDF_PATH", "qpdf", "qpdf"),
            pdftoppm: external_tool::tool_path("PDFTOPPM_PATH", "poppler", "pdftoppm"),
        }
    }

    fn run(&self, args: &[&str], accepted: &[i32]) -> Output {
        let out = Command::new(&self.qpdf)
            .current_dir(&self.dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            accepted.contains(&out.status.code().unwrap()),
            "qpdf {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn count(&self, name: &str) -> u32 {
        let out = self.run(&["--show-npages", name], &[0, 3]);
        String::from_utf8(out.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn render(&self, name: &str, pages: u32) -> Vec<u8> {
        let out = Command::new(&self.pdftoppm)
            .current_dir(&self.dir)
            .args(["-scale-to", "768", name, "page"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut pixels = Vec::new();
        for page in 1..=pages {
            let path = self.dir.join(format!("page-{page}.ppm"));
            let bytes = fs::read(&path).unwrap();
            assert!(bytes.starts_with(b"P6"));
            pixels.extend(bytes);
            fs::remove_file(path).unwrap();
        }
        pixels
    }

    fn check(&self, input: &[u8]) -> i32 {
        fs::write(self.dir.join("in.pdf"), input).unwrap();
        let expected = self
            .run(&["--check", "in.pdf"], &[0, 2, 3])
            .status
            .code()
            .unwrap();
        let report = execute(&Operation::Check, &[input], &mut Vec::new());
        let actual = match &report {
            Ok(r) if r.warnings.is_empty() => 0,
            Ok(_) => 3,
            Err(_) => 2,
        };
        assert_eq!(actual, expected, "{report:?}");
        let count = execute(&Operation::PageCount, &[input], &mut Vec::new());
        let npages = self.run(&["--show-npages", "in.pdf"], &[0, 2, 3]);
        if npages.status.code() == Some(2) {
            assert!(count.is_err());
        } else {
            assert_eq!(
                count.unwrap().page_count,
                std::str::from_utf8(&npages.stdout)
                    .unwrap()
                    .trim()
                    .parse::<u32>()
                    .unwrap()
            );
        }
        expected
    }

    fn compare(&self, op: Operation, inputs: &[&[u8]], args: &[&str]) -> Vec<u8> {
        self.run(args, &[0, 3]);
        let mut bytes = Vec::new();
        let report = execute(&op, inputs, &mut bytes).unwrap();
        fs::write(self.dir.join("rust.pdf"), &bytes).unwrap();
        self.run(&["--check", "rust.pdf"], &[0]);
        let checked = execute(&Operation::Check, &[&bytes], &mut Vec::new()).unwrap();
        assert!(checked.warnings.is_empty(), "{op:?}: {checked:?}");
        if matches!(op, Operation::Rewrite) {
            let admission = requests::run(
                requests::Op::AppendAdmission,
                &[&self.dir.join("rust.pdf")],
                None,
                1,
                &[],
                b"",
            );
            assert!(admission.is_ok());
            let value: serde_json::Value = serde_json::from_slice(&admission.data).unwrap();
            assert_eq!(value["verdict"], "appendable", "{value}");
        }
        let count = self.count("oracle.pdf");
        assert_eq!(report.page_count, count);
        assert_eq!(self.count("rust.pdf"), count);
        let actual = self.render("rust.pdf", count);
        let expected = self.render("oracle.pdf", count);
        assert!(
            actual == expected,
            "{op:?}: {} differing bytes, lengths {} and {}",
            actual.iter().zip(&expected).filter(|(a, b)| a != b).count(),
            actual.len(),
            expected.len()
        );
        bytes
    }
}

fn pdfs(path: &Path, files: &mut Vec<PathBuf>) {
    if path.is_dir() {
        for item in fs::read_dir(path).unwrap() {
            pdfs(&item.unwrap().path(), files);
        }
    } else if path.extension().is_some_and(|ext| ext == "pdf") {
        assert!(path.is_file());
        files.push(path.to_owned());
    }
}

fn selection(input: usize, range: &str) -> Selection {
    Selection {
        input,
        range: Some(range.into()),
    }
}

#[test]
fn structure_corpus_matches_system_qpdf_and_poppler() {
    use Operation::*;
    let oracle = Oracle::new();
    controls(&oracle);
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for source in [
        "../../tests/fixtures/electron/interop",
        "../../tests/fixtures/electron/scans",
        "../../tests/fixtures/electron/test-scanned.pdf",
        "../../tests/fixtures/release/scan-cleanup-four-page-grayscale.pdf",
        "../scan-cleanup/tests/fixtures",
        "tests/fixtures/scan-raster-jpx",
        "tests/fixtures/scan-raster-written-real",
        "tests/fixtures/damaged-recovery/object-identity.pdf",
    ] {
        pdfs(&root.join(source), &mut files);
    }
    files.sort();
    assert!(files.len() >= 89);
    let cases: &[(Operation, &[&str])] = &[
        (Rewrite, &["--stream-data=preserve", "in.pdf", "oracle.pdf"]),
        (
            ConformanceRepair,
            &[
                "--preserve-unreferenced",
                "--stream-data=preserve",
                "in.pdf",
                "oracle.pdf",
            ],
        ),
        (
            LosslessRewrite,
            &[
                "--stream-data=preserve",
                "--object-streams=generate",
                "in.pdf",
                "oracle.pdf",
            ],
        ),
        (
            OptimizeRewrite { recompress: true },
            &[
                "--stream-data=compress",
                "--recompress-flate",
                "--compression-level=9",
                "--object-streams=generate",
                "in.pdf",
                "oracle.pdf",
            ],
        ),
        (
            Rotate {
                rotations: vec![Rotation {
                    degrees: 90,
                    range: "1-z:odd".into(),
                }],
            },
            &["--rotate=90:1-z:odd", "in.pdf", "oracle.pdf"],
        ),
        (
            AssemblePages {
                primary: Some(0),
                selections: vec![selection(0, "z-1")],
                coalesce: false,
            },
            &["in.pdf", "--pages", ".", "z-1", "--", "oracle.pdf"],
        ),
        (
            AssemblePages {
                primary: None,
                selections: vec![Selection {
                    input: 0,
                    range: None,
                }],
                coalesce: true,
            },
            &[
                "--empty",
                // qpdf's default compression can put /FlateDecode on a
                // zero-byte appearance. Poppler versions disagree on how
                // to display that invalid stream. Keep the authored form.
                "--stream-data=preserve",
                "--coalesce-contents",
                "--pages",
                "in.pdf",
                "--",
                "oracle.pdf",
            ],
        ),
    ];
    let mut outputs = 0;
    for (i, path) in files.iter().enumerate() {
        eprintln!("checking {}", path.display());
        let input = fs::read(path).unwrap();
        oracle.check(&input);
        // Bound process launches: exercise all writers on the annotation,
        // multi-page scan and damaged controls, rotate through the rest.
        for (j, (op, args)) in cases.iter().enumerate() {
            if i % cases.len() == j
                || matches!(
                    path.file_name().unwrap().to_str().unwrap(),
                    "reckendorf-1895-scan-1-page.pdf"
                        | "synthetic-annotation-interoperability.pdf"
                        | "scan-cleanup-four-page-grayscale.pdf"
                        | "object-identity.pdf"
                )
            {
                oracle.compare(op.clone(), &[&input], args);
                if path.ends_with("synthetic-annotation-interoperability.pdf")
                    && matches!(op, AssemblePages { primary: None, .. })
                {
                    // A legacy note with an intentionally blank appearance
                    // must remain invisible after importing its page.
                    assert!(oracle.render("rust.pdf", 1) == oracle.render("in.pdf", 1));
                }
                outputs += 1;
            }
        }
    }
    eprintln!("{} inputs, {outputs} matching outputs", files.len());
    let mut broken_content = lopdf::Document::load_mem(&sample("broken")).unwrap();
    broken_content
        .get_object_mut((3, 0))
        .unwrap()
        .as_stream_mut()
        .unwrap()
        .dict
        .set("Filter", "FlateDecode");
    let mut bytes = Vec::new();
    broken_content.save_to(&mut bytes).unwrap();
    assert_eq!(oracle.check(&bytes), 2);
    oracle.check(b"not a document");
    oracle.check(include_bytes!("fixtures/page-engine/aes-crypt-default.pdf"));
}

// R12's two-source probe with an inherited rotation, a page back-link and
// a bookmark. The orphan models objects needed for signature inspection.
fn sample(tag: &str) -> Vec<u8> {
    use lopdf::{dictionary, Document, Object, Stream};
    let mut doc = Document::with_version("1.4");
    doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    let pages = doc.new_object_id();
    let page = doc.new_object_id();
    let a = doc.add_object(Stream::new(dictionary! {}, b"q 0.25 g".to_vec()));
    let b = doc.add_object(Stream::new(dictionary! {}, b"10 40 20 25 re f Q".to_vec()));
    let note = doc.add_object(dictionary! {
        "Type"=>"Annot", "Subtype"=>"Text","P"=>page,
        "Rect"=>vec![1.into(),1.into(),4.into(),4.into()],"Contents"=>Object::string_literal(tag)
    });
    doc.set_object(page,dictionary!{
        "Type"=>"Page","Parent"=>pages,"Contents"=>vec![a.into(),b.into()],"Annots"=>vec![note.into()]
    });
    doc.set_object(
        pages,
        dictionary! {
            "Type"=>"Pages","Kids"=>vec![page.into()],"Count"=>1,"Rotate"=>90,
            "MediaBox"=>vec![0.into(),0.into(),200.into(),150.into()],"Resources"=>dictionary!{}
        },
    );
    let outlines = doc.new_object_id();
    let bookmark = doc.add_object(
        dictionary! {"Title"=>Object::string_literal(tag),"Parent"=>outlines,
        "Dest"=>vec![page.into(),Object::Name(b"Fit".to_vec())]},
    );
    doc.set_object(
        outlines,
        dictionary! {"Type"=>"Outlines","First"=>bookmark,"Last"=>bookmark,"Count"=>1},
    );
    let labels = dictionary! {"Nums"=>vec![0.into(),Object::Dictionary(dictionary!{"P"=>Object::string_literal(tag),"S"=>"D"})]};
    let catalog = doc.add_object(
        dictionary! {"Type"=>"Catalog","Pages"=>pages,"Outlines"=>outlines,"PageLabels"=>labels},
    );
    let info = doc.add_object(dictionary! {"Title"=>Object::string_literal(tag)});
    doc.trailer.set("Root", catalog);
    doc.trailer.set("Info", info);
    doc.add_object(Object::string_literal("orphan"));
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn controls(oracle: &Oracle) {
    use lopdf::{Document, Object};
    for original in [
        include_bytes!("../../../tests/fixtures/electron/generated-text.pdf").as_slice(),
        include_bytes!("../../../tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf")
            .as_slice(),
    ] {
        let mut broken = original.to_vec();
        broken.truncate(broken.windows(9).rposition(|w| w == b"startxref").unwrap());
        broken.extend_from_slice(b"startxref\n9\n%%EOF\n");
        assert_eq!(oracle.check(&broken), 3);
        oracle.compare(
            Operation::Rewrite,
            &[&broken],
            &["--stream-data=preserve", "in.pdf", "oracle.pdf"],
        );
    }
    let a = sample("A");
    let b = sample("B");
    assert_eq!(oracle.check(&a), 0);
    fs::write(oracle.dir.join("b.pdf"), &b).unwrap();
    let bytes = oracle.compare(
        Operation::AssemblePages {
            primary: Some(0),
            selections: vec![selection(1, "1"), selection(0, "r1,z")],
            coalesce: true,
        },
        &[&a, &b],
        &[
            "in.pdf",
            "--coalesce-contents",
            "--pages",
            "b.pdf",
            "1",
            ".",
            "r1,z",
            "--",
            "oracle.pdf",
        ],
    );
    let doc = Document::load_mem(&bytes).unwrap();
    let pages = doc.get_pages();
    let info = doc
        .trailer
        .get_deref(b"Info", &doc)
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(info.get(b"Title").unwrap().as_str().unwrap(), b"A");
    let root = doc
        .catalog()
        .unwrap()
        .get_deref(b"Outlines", &doc)
        .unwrap()
        .as_dict()
        .unwrap();
    let bookmark = root.get_deref(b"First", &doc).unwrap().as_dict().unwrap();
    assert_eq!(
        bookmark.get(b"Dest").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap(),
        pages[&2]
    );
    let labels = doc
        .catalog()
        .unwrap()
        .get_deref(b"PageLabels", &doc)
        .unwrap()
        .as_dict()
        .unwrap();
    let nums = labels.get(b"Nums").unwrap().as_array().unwrap();
    assert_eq!(nums.len(), 6);
    for (pair, tag) in nums.chunks_exact(2).zip([b"B", b"A", b"A"]) {
        let prefix = pair[1]
            .as_dict()
            .unwrap()
            .get(b"P")
            .unwrap()
            .as_str()
            .unwrap();
        assert!(prefix.ends_with(tag));
    }
    let mut notes = std::collections::HashSet::new();
    for (n, page) in pages {
        let dict = doc.get_dictionary(page).unwrap();
        for key in [b"Resources".as_slice(), b"MediaBox", b"Rotate"] {
            assert!(dict.has(key));
        }
        assert!(dict
            .get_deref(b"Contents", &doc)
            .unwrap()
            .as_stream()
            .is_ok());
        let id = dict.get(b"Annots").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap();
        assert!(notes.insert(id));
        let note = doc.get_dictionary(id).unwrap();
        assert_eq!(note.get(b"P").unwrap().as_reference().unwrap(), page);
        assert_eq!(
            note.get(b"Contents").unwrap().as_str().unwrap(),
            if n == 1 { b"B" } else { b"A" }
        );
    }
    // Incremental input must collapse to one revision and keep the latest Info.
    let mut revised = a.clone();
    let base = Document::load_mem(&a).unwrap();
    let info = base.trailer.get(b"Info").unwrap().as_reference().unwrap().0;
    let root = base.trailer.get(b"Root").unwrap().as_reference().unwrap().0;
    let size = base.max_id + 1;
    let offset = revised.len();
    revised.extend(format!("\n{info} 0 obj\n<< /Title (revised) >>\nendobj\n").as_bytes());
    let xref = revised.len();
    revised.extend(format!("xref\n{info} 1\n{:010} 00000 n \ntrailer\n<< /Size {size} /Root {root} 0 R /Info {info} 0 R /Prev {} >>\nstartxref\n{xref}\n%%EOF\n",offset+1,base.xref_start).as_bytes());
    assert_eq!(oracle.check(&revised), 0);
    let result = oracle.compare(
        Operation::Rewrite,
        &[&revised],
        &["--stream-data=preserve", "in.pdf", "oracle.pdf"],
    );
    assert_eq!(result.windows(5).filter(|w| *w == b"%%EOF").count(), 1);
    let updated = Document::load_mem(&result).unwrap();
    assert_eq!(
        updated
            .get_dictionary((info, 0))
            .unwrap()
            .get(b"Title")
            .unwrap()
            .as_str()
            .unwrap(),
        b"revised"
    );
    let mut damaged = a.clone();
    let pos = damaged.windows(9).rposition(|w| w == b"startxref").unwrap();
    damaged.truncate(pos);
    damaged.extend_from_slice(b"startxref\n0\n%%EOF\n");
    assert_eq!(oracle.check(&damaged), 3);
    for (op, keep) in [
        (Operation::Rewrite, false),
        (Operation::ConformanceRepair, true),
    ] {
        let args = if keep {
            vec![
                "--preserve-unreferenced",
                "--stream-data=preserve",
                "in.pdf",
                "oracle.pdf",
            ]
        } else {
            vec!["--stream-data=preserve", "in.pdf", "oracle.pdf"]
        };
        let bytes = oracle.compare(op, &[&damaged], &args);
        assert_eq!(bytes.windows(6).any(|w| w == b"orphan"), keep);
    }
    let modern = oracle.compare(
        Operation::OptimizeRewrite { recompress: false },
        &[&damaged],
        &[
            "--stream-data=preserve",
            "--object-streams=generate",
            "in.pdf",
            "oracle.pdf",
        ],
    );
    assert!(modern.windows(7).any(|w| w == b"/ObjStm"));
    let inspect = |id: &str| {
        execute(
            &Operation::Inspect {
                objects: vec![id.into()],
            },
            &[&modern],
            &mut Vec::new(),
        )
    };
    inspect("0002 00 R").unwrap();
    assert!(inspect("2 +0 R").is_err());
    assert!(inspect("2 1 R").is_err());
    assert_eq!(
        oracle
            .run(&["--show-object=999,0", "rust.pdf"], &[0])
            .stdout,
        b"null\n"
    );
    assert!(inspect("999 0 R").is_err());
    assert!(matches!(
        Document::load_mem(&modern).unwrap().get_object((2, 0)),
        Ok(Object::Dictionary(_))
    ));
}
