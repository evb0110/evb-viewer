use super::requests::{self, Op};
use evb_native_support::{bounded_io::read_file_bounded, NativeErrorCode};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use lopdf::{dictionary, Document, Object, ObjectId, Stream, StringFormat, Writer};
use serde_json::Value;

fn temporary_path(label: &str, extension: &str) -> PathBuf {
    // Tests run in parallel threads and the clock can repeat a value, so a
    // per-process sequence keeps two paths with the same label apart.
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after the Unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "evb-pdf-page-ops-{label}-{}-{nonce}-{sequence}.{extension}",
        std::process::id()
    ))
}

struct RemoveOnDrop(Vec<PathBuf>);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[test]
fn parse_annotations_cli_writes_the_streaming_jsonl_sidecar() {
    let input = temporary_path("parse-input", "pdf");
    let output = temporary_path("parse-output", "jsonl");
    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
    // A note that overhangs the page but is centred on it belongs to the
    // page, a centre on the bottom edge included, as when a split places it;
    // one centred off the page is not this page's note.
    let annotations = [
        ("cli-note", [10, 20, 30, 40]),
        ("overhanging-note", [85, 20, 105, 40]),
        ("bottom-edge-note", [40, -10, 60, 10]),
        ("off-page-note", [300, 20, 320, 40]),
    ]
    .map(|(name, rect)| {
        Object::Reference(document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => rect.map(Object::from).to_vec(),
            "NM" => Object::string_literal(name),
            "Contents" => Object::string_literal("CLI note"),
            "P" => page_id,
        }))
    });
    let vendor = document.add_object(dictionary! {
        "OpaqueBytes" => Object::String(vec![0, 255, 128, 65], StringFormat::Hexadecimal),
    });
    let action = document.add_object(dictionary! {
        "S" => "URI", "URI" => Object::string_literal("https://example.test/reference"),
        "Vendor" => vendor,
    });
    let link = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link", "NM" => Object::string_literal("cli-note"),
        "Rect" => vec![0.into(), 0.into(), 20.into(), 20.into()], "A" => action,
    });
    let mut page_annotations = annotations.to_vec();
    page_annotations.insert(0, Object::Reference(link));
    for name in [None, Some(" \t\n ")] {
        let mut entry = dictionary! {
            "Type" => "Annot", "Subtype" => "link",
            "Rect" => vec![0.into(), 0.into(), 20.into(), 20.into()], "A" => action,
        };
        if let Some(name) = name {
            entry.set("NM", Object::string_literal(name));
        }
        page_annotations.insert(0, Object::Reference(document.add_object(entry)));
    }
    document.set_object(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Annots" => page_annotations,
        },
    );
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();

    let result = requests::run(
        Op::ParseAnnotationsToSink,
        &[input.as_ref()],
        Some(output.as_ref()),
        0,
        &[],
        "D:20260830130000Z".as_bytes(),
    );
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));

    let sidecar = fs::read_to_string(&output).unwrap();
    let mut lines = sidecar.lines();
    let header = serde_json::from_str::<serde_json::Value>(lines.next().unwrap()).unwrap();
    assert_eq!(header["format"], "evb-pdf-annotation-parse");
    assert_eq!(header["schemaVersion"], 1);
    let chunk = serde_json::from_str::<serde_json::Value>(lines.next().unwrap()).unwrap();
    let kind_of = |name: &str| {
        chunk["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == name)
            .map(|entry| entry["kind"].clone())
    };
    let renamed_note = chunk["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["objectNumber"] == annotations[0].as_reference().unwrap().0)
        .unwrap();
    assert_eq!(renamed_note["kind"], "note");
    assert_ne!(renamed_note["name"], "cli-note");
    assert_eq!(kind_of("overhanging-note").unwrap(), "note");
    assert_eq!(kind_of("bottom-edge-note").unwrap(), "note");
    assert_ne!(kind_of("off-page-note").unwrap(), "note");
    assert!(kind_of("cli-note").is_none());
    assert!(lines.next().is_none());

    let mutations = temporary_path("foreign-link-edit", "json");
    let saved = temporary_path("foreign-link-saved", "pdf");
    fs::copy(&input, &saved).unwrap();
    fs::write(&mutations, r#"{"freeTextNotes":[{"pageIndex":0,"stableKey":"overhanging-note","text":"Edited note","markerRect":{"left":0.1,"top":0.1,"width":0.2,"height":0.2}}]}"#).unwrap();
    let result = requests::mutations(&input, &saved, &mutations, "D:20260830140000Z", None);
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    let saved_document = Document::load(&saved).unwrap();
    for id in [link, action, vendor] {
        assert_eq!(
            saved_document.get_object(id).unwrap(),
            document.get_object(id).unwrap()
        );
    }
    let edited = saved_document
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|value| {
            saved_document
                .get_dictionary(value.as_reference().ok()?)
                .ok()
        })
        .find(|dict| {
            dict.get(b"NM").ok().and_then(|value| value.as_str().ok())
                == Some(b"overhanging-note".as_slice())
        })
        .unwrap();
    assert_eq!(
        lopdf::decode_text_string(edited.get(b"Contents").unwrap()).unwrap(),
        "Edited note"
    );

    fs::remove_file(input).unwrap();
    fs::remove_file(output).unwrap();
    fs::remove_file(mutations).unwrap();
    fs::remove_file(saved).unwrap();
}

#[test]
fn parse_annotations_decodes_pdfdocencoding_text_strings() {
    let input = temporary_path("parse-pdfdocencoding-input", "pdf");
    let output = temporary_path("parse-pdfdocencoding-output", "jsonl");
    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
    // Without a Unicode BOM a PDF text string is PDFDocEncoding, where 0xE9
    // is é. Written by other tools, such strings are valid and must not
    // decode to U+FFFD.
    let note_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => vec![10.into(), 20.into(), 30.into(), 40.into()],
        "NM" => Object::string_literal("pdfdoc-note"),
        "Contents" => Object::String(b"caf\xe9".to_vec(), StringFormat::Hexadecimal),
        "T" => Object::String(b"Jos\xe9".to_vec(), StringFormat::Hexadecimal),
        "P" => page_id,
    });
    document.set_object(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Annots" => vec![Object::Reference(note_id)],
        },
    );
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();

    let result = requests::run(
        Op::ParseAnnotationsToSink,
        &[input.as_ref()],
        Some(output.as_ref()),
        0,
        &[],
        "D:20260830130000Z".as_bytes(),
    );
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));

    let sidecar = fs::read_to_string(&output).unwrap();
    let chunk = serde_json::from_str::<serde_json::Value>(sidecar.lines().nth(1).unwrap()).unwrap();
    let entry = chunk["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "pdfdoc-note")
        .unwrap();
    assert_eq!(entry["kind"], "note");
    assert_eq!(entry["contents"], "café");
    assert_eq!(entry["author"], "José");

    fs::remove_file(input).unwrap();
    fs::remove_file(output).unwrap();
}

#[test]
fn parse_annotations_cli_attaches_reader_replies_to_supported_parents() {
    // PyMuPDF 1.28.2 wrote a highlight and square, each with a /Text /IRT child.
    let input = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/electron/reader-highlight-replies.pdf");
    let fixture = input;
    let input = temporary_path("reader-replies", "pdf");
    let mut document = Document::load(fixture).unwrap();
    for object in document.objects.values_mut() {
        if let Ok(dict) = object.as_dict_mut() {
            if dict.has(b"IRT") {
                dict.set("State", Object::string_literal("Accepted"));
                dict.set("StateModel", Object::string_literal("Review"));
            }
        }
    }
    document.save(&input).unwrap();
    let original = fs::read(&input).unwrap();
    let output = temporary_path("reader-replies", "jsonl");
    let result = requests::run(
        Op::ParseAnnotationsToSink,
        &[input.as_ref()],
        Some(output.as_ref()),
        0,
        &[],
        "D:20260830130000Z".as_bytes(),
    );
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    let sidecar = fs::read_to_string(&output).unwrap();
    fs::remove_file(output).unwrap();
    let entries: Vec<serde_json::Value> = sidecar
        .lines()
        .skip(1)
        .flat_map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["entries"]
                .as_array()
                .unwrap()
                .clone()
        })
        .collect();
    assert_eq!(entries.len(), 2, "Replies must not become top-level notes");
    for (kind, contents, author) in [
        ("highlight", "Reader reply on highlight", "Reply author"),
        ("shape", "Reader reply on square", "Square reply author"),
    ] {
        let parent = entries.iter().find(|entry| entry["kind"] == kind).unwrap();
        assert_eq!(parent["replies"].as_array().map(Vec::len), Some(1));
        assert_eq!(parent["replies"][0]["contents"], contents);
        assert_eq!(parent["replies"][0]["author"], author);
        assert_eq!(parent["replies"][0]["state"], "Accepted");
        assert_eq!(parent["replies"][0]["stateModel"], "Review");
    }
    assert_eq!(fs::read(&input).unwrap(), original);
    fs::remove_file(input).unwrap();
}

#[test]
fn malformed_reply_preserves_its_square_and_readable_thread() {
    let input = temporary_path("malformed-reply", "pdf");
    let output = temporary_path("malformed-reply", "jsonl");
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/electron/reader-highlight-replies.pdf");
    let mut document = Document::load(fixture).unwrap();
    let page_id = *document.get_pages().values().next().unwrap();
    let square_id = document
        .objects
        .iter()
        .find_map(|(id, object)| {
            let dict = object.as_dict().ok()?;
            (dict.get(b"Subtype").ok()?.as_name().ok()? == b"Square").then_some(*id)
        })
        .unwrap();
    let malformed_id = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "IRT" => square_id,
        "NM" => Object::string_literal("unreadable-reply"), "Contents" => 123,
    });
    let nested_id = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "IRT" => malformed_id,
        "Contents" => Object::string_literal("Readable descendant"),
    });
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .get_mut(b"Annots")
        .unwrap()
        .as_array_mut()
        .unwrap()
        .extend([
            Object::Reference(malformed_id),
            Object::Reference(nested_id),
        ]);
    document.save(&input).unwrap();
    let original = fs::read(&input).unwrap();
    let result = requests::run(
        Op::ParseAnnotationsToSink,
        &[input.as_ref()],
        Some(output.as_ref()),
        0,
        &[],
        "D:20260830130000Z".as_bytes(),
    );
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    let entries: Vec<serde_json::Value> = fs::read_to_string(&output)
        .unwrap()
        .lines()
        .skip(1)
        .flat_map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["entries"]
                .as_array()
                .unwrap()
                .clone()
        })
        .collect();
    let square = entries
        .iter()
        .find(|entry| entry["objectNumber"] == square_id.0)
        .unwrap();
    assert_eq!(
        square["kind"], "shape",
        "Unreadable child must not demote its parent"
    );
    assert_eq!(
        square["replies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|reply| reply["contents"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["Reader reply on square", "Readable descendant"]
    );
    let unreadable = entries
        .iter()
        .find(|entry| entry["objectNumber"] == malformed_id.0)
        .unwrap();
    assert_eq!(unreadable["kind"], "foreign");
    assert_eq!(unreadable["reason"], "/Contents must be a PDF string");
    assert_eq!(entries.len(), 3);
    assert_eq!(
        fs::read(&input).unwrap(),
        original,
        "Import must leave PDF bytes intact"
    );
    fs::remove_file(input).unwrap();
    fs::remove_file(output).unwrap();
}

fn metadata_command(operation: Op, input: &Path, output: Option<&Path>) -> Value {
    let (flags, pages, payload): (u32, &[u32], &[u8]) = match operation {
        Op::ReadPageSizesSidecar | Op::AppendAdmission => (1, &[], b""),
        Op::GetPageGeometry => (0, &[1], b""),
        Op::ParseAnnotationsToSink => (0, &[], b"D:20260830130000Z"),
        _ => (0, &[], b""),
    };
    let result = requests::run(operation, &[input], output, flags, pages, payload);
    assert!(
        result.is_ok(),
        "{operation:?}: {}",
        String::from_utf8_lossy(&result.error)
    );
    match output {
        None => serde_json::from_slice(&result.data).unwrap(),
        Some(output) => Value::Array(
            fs::read_to_string(output)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
        ),
    }
}

#[test]
fn opening_catalog_preserves_the_first_page_without_loading_bookmarks() {
    use evb_pdf_reader::pdf_source::{
        reset_source_pdf_loaded_object_count, source_pdf_loaded_object_count,
    };
    use serde_json::json;

    let open = |bookmarks: usize, named: bool, damaged_labels: bool| {
        let input = temporary_path("opening-catalog", "pdf");
        let _cleanup = RemoveOnDrop(vec![input.clone()]);
        let mut doc = Document::with_version("1.4");
        let pages = doc.new_object_id();
        let page1 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        });
        let page2 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 320.into(), 480.into()],
        });
        doc.set_object(
            pages,
            dictionary! {
                "Type" => "Pages", "Count" => 2,
                "Kids" => vec![Object::Reference(page1), Object::Reference(page2)],
            },
        );
        let root = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
        doc.trailer.set("Root", root);
        let dest = Object::Array(vec![page2.into(), Object::Name(b"Fit".to_vec())]);
        let action = if named {
            let names = doc.add_object(dictionary! {
                "Names" => vec![Object::string_literal("start"), dest],
            });
            doc.catalog_mut()
                .unwrap()
                .set("Names", dictionary! { "Dests" => names });
            Object::string_literal("start")
        } else {
            dest
        };
        let catalog = doc.catalog_mut().unwrap();
        catalog.set("OpenAction", action);
        catalog.set(
            "AcroForm",
            dictionary! { "XFA" => Object::Array(vec![]), "Fields" => Object::Array(vec![]) },
        );
        catalog.set("PageLabels", if damaged_labels {
            Object::Integer(42)
        } else {
            dictionary! { "Nums" => vec![0.into(), Object::Dictionary(dictionary! { "S" => "r" })] }.into()
        });
        for i in 0..bookmarks {
            doc.add_bookmark(
                lopdf::Bookmark::new(format!("Section {i}"), [0.; 3], 0, page1),
                None,
            );
        }
        if let Some(root) = doc.build_outline() {
            doc.catalog_mut().unwrap().set("Outlines", root);
        }
        doc.save(&input).unwrap();
        let run = |operation| metadata_command(operation, &input, None);
        reset_source_pdf_loaded_object_count();
        let opening = run(Op::ReadOpeningCatalog);
        let loaded = source_pdf_loaded_object_count();
        let full = run(Op::ReadCatalog);
        assert_eq!(full["bookmarks"].as_array().unwrap().len(), bookmarks);
        assert_eq!(opening["openingPageIndex"], 1);
        assert_eq!(opening["xfaForm"], "pure");
        if damaged_labels {
            assert_eq!(opening["pageLabels"], json!([]));
        } else {
            assert_eq!(opening["pageLabels"][0]["style"], "r");
        }
        assert_eq!(opening["pageLabels"], full["pageLabels"]);
        let geometry = run(Op::ReadPageSizes);
        assert_eq!(geometry["pages"][1]["widthPoints"], json!(320.0));
        assert_eq!(geometry["pages"][1]["heightPoints"], json!(480.0));
        assert!(
            opening.get("bookmarks").is_none(),
            "the opening reply must not carry the editor outline"
        );
        loaded
    };
    for named in [false, true] {
        assert_eq!(
            open(256, named, false),
            open(0, named, false),
            "unopened outlines should not add first-page work"
        );
    }
    open(1, true, true);
}

#[test]
fn opening_catalog_only_reads_named_destinations_for_actions_that_can_use_them() {
    use evb_pdf_reader::pdf_source::{
        reset_source_pdf_loaded_object_count, source_pdf_loaded_object_count,
    };

    // Internal links may use a large destination directory even when opening the file
    // never consults it. Compare object reads, not wall time or cache warmth.
    let run = |entries: usize, action: &str, legacy: bool| {
        let input = temporary_path("opening-destinations", "pdf");
        let _cleanup = RemoveOnDrop(vec![input.clone()]);
        let mut doc = Document::with_version("1.4");
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages });
        doc.set_object(
            pages,
            dictionary! {
                "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(page)],
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 200.into()],
            },
        );
        let dest = Object::Array(vec![page.into(), Object::Name(b"Fit".to_vec())]);
        let mut catalog = dictionary! {
            "Type" => "Catalog", "Pages" => pages,
            "PageLabels" => dictionary! { "Nums" => vec![0.into(), dictionary! { "S" => "r" }.into()] },
        };
        let mut names = Vec::new();
        let mut dests = lopdf::Dictionary::new();
        for i in 0..entries {
            let key = format!("link-{i:04}");
            let id = doc.add_object(dest.clone());
            names.extend([Object::string_literal(key.as_bytes()), id.into()]);
            dests.set(key.as_bytes(), id);
        }
        if entries != 0 {
            if legacy {
                catalog.set("Dests", doc.add_object(dests));
            } else {
                let tree = doc.add_object(dictionary! { "Names" => names });
                catalog.set("Names", dictionary! { "Dests" => tree });
            }
        }
        match action {
            "direct" => catalog.set("OpenAction", dest),
            "named" => catalog.set("OpenAction", Object::string_literal("link-0000")),
            "none" => {}
            _ => unreachable!(),
        }
        let root = doc.add_object(catalog);
        doc.trailer.set("Root", root);
        doc.save(&input).unwrap();
        reset_source_pdf_loaded_object_count();
        let result = metadata_command(Op::ReadOpeningCatalog, &input, None);
        let count = source_pdf_loaded_object_count();
        assert_eq!(result["pageLabels"][0]["style"], "r");
        assert_eq!(
            result["openingPageIndex"].as_u64(),
            (action != "none").then_some(0)
        );
        count
    };
    for legacy in [false, true] {
        for action in ["none", "direct"] {
            assert_eq!(
                run(256, action, legacy),
                run(0, action, legacy),
                "unrelated destinations added work for {action}, legacy={legacy}"
            );
        }
        run(1, "named", legacy);
    }
}

const EAGER_PDF_BYTE_CEILING: usize = 512 * 1024 * 1024;
const STRUCTURAL_METADATA_STREAM_BYTES: i64 = EAGER_PDF_BYTE_CEILING as i64 + 1;

struct MetadataFixtureBase {
    bytes: Vec<u8>,
    xref: u64,
    root: ObjectId,
}

impl MetadataFixtureBase {
    fn serialize(document: &mut Document) -> Self {
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        let marker = b"startxref\n";
        let offset = bytes
            .windows(marker.len())
            .rposition(|part| part == marker)
            .unwrap();
        let xref = std::str::from_utf8(&bytes[offset + marker.len()..])
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let root = document
            .trailer
            .get(b"Root")
            .unwrap()
            .as_reference()
            .unwrap();
        // lopdf writes its xref stream after max_id without advancing it.
        document.new_object_id();
        Self { bytes, xref, root }
    }

    /// Every variant has the immutable base xref and one terminal xref that
    /// lists only the changed objects and the sparse stream.
    fn write_variant(
        &self,
        input: &Path,
        stream_bytes: i64,
        padding_id: u32,
        changed: &[ObjectId],
        mut write_body: impl FnMut(&mut BufWriter<File>, ObjectId),
    ) {
        let mut file = BufWriter::new(File::create(input).unwrap());
        file.write_all(&self.bytes).unwrap();
        let mut entries = Vec::with_capacity(changed.len());
        for &id @ (number, generation) in changed {
            let offset = file.stream_position().unwrap();
            writeln!(file, "{number} {generation} obj").unwrap();
            write_body(&mut file, id);
            write!(file, "\nendobj\n").unwrap();
            entries.push((number, generation, offset));
        }
        entries.sort_unstable();
        let padding_offset = file.stream_position().unwrap();
        write!(
            file,
            "{padding_id} 0 obj\n<< /Length {stream_bytes} >>\nstream\n"
        )
        .unwrap();
        // A valid sparse stream selects structural admission without writing its payload.
        file.seek(SeekFrom::Current(stream_bytes)).unwrap();
        write!(file, "\nendstream\nendobj\n").unwrap();
        let xref = file.stream_position().unwrap();
        writeln!(file, "xref").unwrap();
        for (number, generation, offset) in entries {
            write!(file, "{number} 1\n{offset:010} {generation:05} n \n").unwrap();
        }
        let (root, generation) = self.root;
        write!(file, "{padding_id} 1\n{padding_offset:010} 00000 n \ntrailer\n<< /Size {} /Root {root} {generation} R /Prev {} >>\nstartxref\n{xref}\n%%EOF\n", padding_id + 1, self.xref).unwrap();
        file.flush().unwrap();
    }

    fn save(&self, document: &Document, input: &Path, stream_bytes: i64, changed: &[ObjectId]) {
        self.write_variant(
            input,
            stream_bytes,
            document.max_id + 1,
            changed,
            |file, id| {
                Writer::write_object(file, document.get_object(id).unwrap()).unwrap();
            },
        );
    }
}

fn save_metadata_fixture(document: &mut Document, input: &Path, stream_bytes: i64) {
    MetadataFixtureBase::serialize(document).save(document, input, stream_bytes, &[]);
}

#[test]
fn large_metadata_reads_keep_inherited_geometry_catalog_and_note_recovery_dependencies() {
    let input = temporary_path("metadata-graph", "pdf");
    let sizes = temporary_path("metadata-geometry", "jsonl");
    let annotations = temporary_path("metadata-annotations", "jsonl");
    let index = temporary_path("metadata-index", "jsonl");
    let _cleanup = RemoveOnDrop(vec![
        input.clone(),
        sizes.clone(),
        annotations.clone(),
        index.clone(),
    ]);
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let first = document.new_object_id();
    let second = document.new_object_id();
    let media = document.add_object(Object::Array(vec![
        (-10).into(),
        (-20).into(),
        200.into(),
        100.into(),
    ]));
    let crop = document.add_object(Object::Array(vec![
        0.into(),
        0.into(),
        190.into(),
        90.into(),
    ]));
    let rotate = document.add_object(Object::Integer(90));
    let user_unit = document.add_object(Object::Real(2.0));
    let font_bytes = b"private font bytes\0retained";
    let font_stream = document.add_object(Stream::new(dictionary! {}, font_bytes.to_vec()));
    let descriptor =
        document.add_object(dictionary! {"Type" => "FontDescriptor", "FontFile2" => font_stream});
    let font = document.add_object(
        dictionary! {"Type" => "Font", "Subtype" => "TrueType", "FontDescriptor" => descriptor},
    );
    let image_bytes = b"\xff\xd8private image bytes\xff\xd9";
    let image = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 1, "Height" => 1,
            "Filter" => "DCTDecode", "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
        },
        image_bytes.to_vec(),
    ));
    let nested_form = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "Resources" => dictionary! {"XObject" => dictionary! {"Picture" => image}},
        },
        b"/Picture Do".to_vec(),
    ));
    let appearance = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! {"PrivateFont" => font},
                "XObject" => dictionary! {"Nested" => nested_form},
            },
        },
        b"BT /PrivateFont 10 Tf (note) Tj ET /Nested Do".to_vec(),
    ));
    let vendor_child = document.add_object(dictionary! {
        "Payload" => Object::String(vec![0xaa, 0, 0x55], StringFormat::Hexadecimal),
    });
    let shared_outline = document.add_object(dictionary! {
        "Title" => Object::string_literal("Shared action record"), "VendorChild" => vendor_child,
    });
    let private_value = document.add_object(dictionary! {
        "VendorOutline" => shared_outline,
        "VendorValue" => Object::String(vec![0xff, 0, 0x41], StringFormat::Hexadecimal),
        "Nested" => dictionary! {"Type" => "Catalog", "VendorChild" => vendor_child, "P" => vendor_child},
        "NestedPage" => dictionary! {"Type" => "Page", "VendorChild" => vendor_child},
    });
    document.get_dictionary_mut(private_value).unwrap().set(
        b"Opaque Key".to_vec(),
        Object::String(vec![17, 0, 240], StringFormat::Hexadecimal),
    );
    let popup = document.new_object_id();
    let note = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "P" => first,
        "Rect" => vec![20.into(), 20.into(), 40.into(), 40.into()],
        "NM" => Object::string_literal("private-note"),
        "Contents" => Object::string_literal("A note with complete recovery"),
        "Popup" => popup, "AP" => dictionary! {"N" => appearance}, "VendorDetails" => private_value,
    });
    document.set_object(
        popup,
        dictionary! {"Type" => "Annot", "Subtype" => "Popup", "Parent" => note, "P" => first},
    );
    let reply = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link", "P" => second, "IRT" => note,
        "Contents" => Object::string_literal("A reply on another page"),
    });
    // Dense producer link payloads are foreign to the annotation editor. Their
    // metadata must stream without retaining unused actions and private arrays.
    let link_subtype = document.add_object(Object::Name(b"Link".to_vec()));
    let links = (0..1024)
        .map(|index| {
            Object::Reference(document.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => link_subtype,
                "NM" => Object::string_literal(format!("producer-link-{index}")),
                "A" => dictionary! {"S" => "URI", "URI" => Object::string_literal("https://example.test/reference")},
                "ProducerPayload" => vec![Object::Integer(7); 4096],
            }))
        })
        .collect::<Vec<_>>();
    document
        .get_dictionary_mut(private_value)
        .unwrap()
        .set("VendorLink", links[0].clone());
    let mut page_annots = vec![Object::Reference(note), Object::Reference(popup)];
    page_annots.extend(links);
    let irrelevant = document.add_object(Object::Array(vec![Object::Integer(9); 1_000_000]));
    let mut direct_link = dictionary! {
        "Type" => "Annot", "Subtype" => link_subtype,
        "NM" => Object::string_literal("direct-(text)\\box"),
    };
    direct_link.set(b"Discarded\0Key".to_vec(), Object::Reference(irrelevant));
    page_annots.push(Object::Dictionary(direct_link));
    let mut direct_box = dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText",
        "NM" => Object::string_literal("direct-(text)\\box"),
        "Rect" => vec![20.into(), 20.into(), 40.into(), 40.into()],
        "Contents" => Object::string_literal("Direct text box"),
        "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
    };
    direct_box.set(
        b"Managed\0Key".to_vec(),
        Object::String(vec![34, 0, 255], StringFormat::Hexadecimal),
    );
    page_annots.push(Object::Dictionary(direct_box));
    let annots = document.add_object(Object::Array(page_annots));
    document.set_object(first, dictionary! {"Type" => "Page", "Parent" => pages, "Annots" => annots, "UserUnit" => user_unit});
    let deep_value = (0..80).fold(Object::Integer(7), |value, _| Object::Array(vec![value]));
    document
        .get_dictionary_mut(first)
        .unwrap()
        .set("EVBDeep", deep_value);
    let later_note = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "P" => second,
        "NM" => Object::string_literal("direct-(text)\\box"),
        "Rect" => vec![20.into(), 20.into(), 40.into(), 40.into()],
        "Contents" => Object::string_literal("Later note"),
    });
    document.set_object(
        second,
        dictionary! {
            "Type" => "Page", "Parent" => pages, "Annots" => vec![Object::Reference(reply), Object::Reference(later_note)],
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 300.into()],
            "CropBox" => vec![0.into(), 0.into(), 400.into(), 300.into()], "Rotate" => 0,
        },
    );
    document.set_object(
        pages,
        dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(first), Object::Reference(second)],
            "Count" => 2, "MediaBox" => media, "CropBox" => crop, "Rotate" => rotate,
        },
    );
    let label = document.add_object(dictionary! {"Type" => "PageLabel", "S" => "r", "P" => Object::string_literal("Part-"), "St" => 3});
    let labels = document
        .add_object(dictionary! {"Nums" => vec![Object::Integer(0), Object::Reference(label)]});
    let file_spec = document.add_object(dictionary! {
        "Type" => "Filespec", "F" => Object::string_literal("reference.pdf"),
        "VendorDetails" => private_value,
    });
    let action = document.add_object(dictionary! {"S" => "GoToR", "F" => file_spec, "D" => vec![0.into(), Object::Name(b"Fit".to_vec())]});
    let structure = document
        .add_object(dictionary! {"Type" => "StructElem", "P" => irrelevant, "K" => irrelevant});
    let outline = document.add_object(
        dictionary! {"Title" => Object::string_literal("External reference"), "A" => action, "SE" => structure, "Parent" => structure,
            "Next" => dictionary! {
                "Title" => Object::string_literal("Direct sibling"), "Dest" => vec![Object::Reference(second), Object::Name(b"Fit".to_vec())],
                "F" => 3, "C" => vec![1.into(), 0.into(), 0.into()], "Next" => shared_outline,
                "SE" => vec![Object::Integer(7); 1_000_000], "Parent" => structure,
            },
        },
    );
    let outlines = document.add_object(dictionary! {"First" => outline});
    let root = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages, "PageLabels" => labels, "Outlines" => outlines});
    document.trailer.set("Root", root);
    let base = MetadataFixtureBase::serialize(&mut document);
    base.save(&document, &input, STRUCTURAL_METADATA_STREAM_BYTES, &[]);
    assert_eq!(
        read_file_bounded(&input, EAGER_PDF_BYTE_CEILING, "PDF input")
            .unwrap_err()
            .code,
        NativeErrorCode::TooLarge
    );

    let geometry = metadata_command(Op::ReadPageSizesSidecar, &input, Some(&sizes));
    assert_eq!(geometry[0]["pageCount"], 2);
    assert_eq!(geometry[1]["pages"][0]["widthPoints"], 190.0);
    assert_eq!(geometry[1]["pages"][0]["heightPoints"], 90.0);
    assert_eq!(geometry[1]["pages"][0]["rotation"], 90);
    assert_eq!(geometry[1]["pages"][0]["userUnit"], 2.0);
    assert_eq!(geometry[1]["pages"][1]["widthPoints"], 400.0);
    let crop_geometry = metadata_command(Op::GetPageGeometry, &input, None);
    assert_eq!(
        crop_geometry,
        serde_json::json!({
            "mediaBox": {"x": -10.0, "y": -20.0, "width": 210.0, "height": 120.0},
            "cropBox": {"x": 0.0, "y": 0.0, "width": 190.0, "height": 90.0},
            "rotation": 90,
            "userUnit": 2.0,
        })
    );
    let catalog = metadata_command(Op::ReadCatalog, &input, None);
    assert_eq!(catalog["bookmarks"][1]["title"], "Direct sibling");
    assert_eq!(catalog["bookmarks"][1]["pageIndex"], 1);
    assert_eq!(catalog["bookmarks"][1]["bold"], true);
    assert_eq!(catalog["bookmarks"][1]["italic"], true);
    assert_eq!(catalog["bookmarks"][1]["color"], "#ff0000");
    assert_eq!(catalog["pageLabels"][0]["prefix"], "Part-");
    assert_eq!(catalog["pageLabels"][0]["start"], 3);
    assert!(
        catalog["bookmarks"][0]["originalAction"].is_object(),
        "The external bookmark action must retain its vendor dependency graph"
    );
    fn member<'a>(value: &'a Value, key: &str) -> &'a Value {
        &value["dict"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pair| pair[0] == key)
            .unwrap()[1]
    }
    let file_spec = member(&catalog["bookmarks"][0]["originalAction"], "F");
    let filename = member(file_spec, "F");
    assert_eq!(
        filename.get("literal").or_else(|| filename.get("hex")),
        Some(&serde_json::json!(b"reference.pdf"))
    );
    let shared_payload = member(
        member(
            member(member(file_spec, "VendorDetails"), "VendorOutline"),
            "VendorChild",
        ),
        "Payload",
    );
    assert_eq!(shared_payload["hex"], serde_json::json!([170, 0, 85]));
    let vendor_value = member(member(file_spec, "VendorDetails"), "VendorValue");
    assert_eq!(
        vendor_value
            .get("literal")
            .or_else(|| vendor_value.get("hex")),
        Some(&serde_json::json!([255, 0, 65]))
    );
    let vendor_payload = member(
        member(
            member(member(file_spec, "VendorDetails"), "Nested"),
            "VendorChild",
        ),
        "Payload",
    );
    assert_eq!(
        vendor_payload.get("hex"),
        Some(&serde_json::json!([170, 0, 85]))
    );
    let vendor_payload = member(
        member(
            member(member(file_spec, "VendorDetails"), "NestedPage"),
            "VendorChild",
        ),
        "Payload",
    );
    assert_eq!(
        vendor_payload.get("hex"),
        Some(&serde_json::json!([170, 0, 85]))
    );
    let parsed = metadata_command(Op::ParseAnnotationsToSink, &input, Some(&annotations));
    let note = &parsed[1]["entries"][0];
    assert_eq!(note["kind"], "note");
    assert_eq!(note["replies"][0]["contents"], "A reply on another page");
    assert_eq!(parsed[1]["entries"].as_array().unwrap().len(), 3);
    assert_eq!(parsed[1]["entries"][1]["kind"], "foreign");
    assert_eq!(parsed[1]["entries"][1]["subtype"], "FreeText");
    assert_ne!(parsed[1]["entries"][1]["name"], "direct-(text)\\box");
    assert_eq!(parsed[1]["entries"][2]["kind"], "note");
    assert_eq!(parsed[1]["entries"][2]["contents"], "Later note");
    assert_ne!(parsed[1]["entries"][2]["name"], "direct-(text)\\box");
    let recovery = note["recoveryData"].as_str().unwrap();
    let recovery: Vec<u8> = recovery
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect();
    let recovered = Document::load_mem(&recovery).unwrap();
    let note = recovered
        .get_object(
            recovered
                .trailer
                .get(b"Root")
                .unwrap()
                .as_reference()
                .unwrap(),
        )
        .unwrap()
        .as_dict()
        .unwrap();
    let vendor = recovered
        .get_object(note.get(b"VendorDetails").unwrap().as_reference().unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(
        vendor.get(b"VendorValue").unwrap().as_str().unwrap(),
        &[0xff, 0, 0x41]
    );
    assert_eq!(
        vendor.get(b"Opaque Key").unwrap().as_str().unwrap(),
        &[17, 0, 240]
    );
    let nested = vendor.get(b"Nested").unwrap().as_dict().unwrap();
    let child = recovered
        .get_object(nested.get(b"VendorChild").unwrap().as_reference().unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(
        child.get(b"Payload").unwrap().as_str().unwrap(),
        &[0xaa, 0, 0x55]
    );
    let child = recovered
        .get_object(nested.get(b"P").unwrap().as_reference().unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(
        child.get(b"Payload").unwrap().as_str().unwrap(),
        &[0xaa, 0, 0x55]
    );
    let recovered_link = recovered
        .get_object(vendor.get(b"VendorLink").unwrap().as_reference().unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(
        recovered_link
            .get(b"ProducerPayload")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        4096
    );
    let nested = vendor.get(b"NestedPage").unwrap().as_dict().unwrap();
    let child = recovered
        .get_object(nested.get(b"VendorChild").unwrap().as_reference().unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(
        child.get(b"Payload").unwrap().as_str().unwrap(),
        &[0xaa, 0, 0x55]
    );
    assert!(recovered.objects.values().any(|object| object
        .as_stream()
        .is_ok_and(|stream| stream.content == font_bytes)));
    assert!(recovered.objects.values().any(|object| object
        .as_stream()
        .is_ok_and(|stream| stream.content == image_bytes)));
    let indexed = metadata_command(Op::AnnotationNameIndex, &input, Some(&index));
    assert_eq!(indexed[0]["pageCount"], 2);
    assert!(indexed[1]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "private-note"));
    assert_eq!(
        indexed[1]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("producer-link-")))
            .count(),
        1024
    );
    assert_eq!(
        indexed[1]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["objectNumber"] == 0 && entry["name"] == "direct-(text)\\box")
            .count(),
        2
    );
    document
        .get_dictionary_mut(root)
        .unwrap()
        .set("Outlines", 7);
    base.save(&document, &input, STRUCTURAL_METADATA_STREAM_BYTES, &[root]);
    let broken_outline = metadata_command(Op::ReadCatalog, &input, None);
    assert!(broken_outline["bookmarksError"].is_string());
    assert_eq!(broken_outline["pageLabels"][0]["prefix"], "Part-");
    document
        .get_dictionary_mut(root)
        .unwrap()
        .set("Outlines", outlines);
    document
        .get_dictionary_mut(label)
        .unwrap()
        .set("S", "invalid");
    base.save(
        &document,
        &input,
        STRUCTURAL_METADATA_STREAM_BYTES,
        &[label],
    );
    let skipped_labels = metadata_command(Op::ReadCatalog, &input, None);
    assert_eq!(skipped_labels["pageLabels"], serde_json::json!([]));
    assert_eq!(
        skipped_labels["bookmarks"][0]["title"],
        "External reference"
    );
    let first_deep_label = document.max_id + 1;
    let mut deep_labels = labels;
    for _ in 0..260 {
        deep_labels =
            document.add_object(dictionary! { "Kids" => vec![Object::Reference(deep_labels)] });
    }
    document
        .get_dictionary_mut(root)
        .unwrap()
        .set("PageLabels", Object::Reference(deep_labels));
    let changed = std::iter::once(root)
        .chain(std::iter::once(label))
        .chain((first_deep_label..=deep_labels.0).map(|number| (number, 0)))
        .collect::<Vec<_>>();
    base.save(
        &document,
        &input,
        STRUCTURAL_METADATA_STREAM_BYTES,
        &changed,
    );
    let broken_labels = metadata_command(Op::ReadCatalog, &input, None);
    assert!(broken_labels["pageLabelsError"].is_string());
    assert_eq!(broken_labels["bookmarks"][0]["title"], "External reference");
    document.get_dictionary_mut(label).unwrap().set("S", "D");
    document
        .get_dictionary_mut(root)
        .unwrap()
        .set("PageLabels", labels);
    let direct_outline = dictionary! {"First" => Object::Dictionary(document.get_dictionary(outline).unwrap().clone())};
    document
        .get_dictionary_mut(root)
        .unwrap()
        .set("Outlines", direct_outline);
    base.save(
        &document,
        &input,
        STRUCTURAL_METADATA_STREAM_BYTES,
        &[root, label],
    );
    let direct_outline = metadata_command(Op::ReadCatalog, &input, None);
    let mut expected_direct_bookmarks = catalog["bookmarks"].clone();
    assert!(
        expected_direct_bookmarks[0]
            .as_object_mut()
            .unwrap()
            .remove("sourceActionItem")
            .is_some(),
        "indirect outline item with /A must carry sourceActionItem"
    );
    assert!(
        direct_outline["bookmarks"][0]
            .get("sourceActionItem")
            .is_none(),
        "direct inline outline dictionary has no indirect sourceActionItem"
    );
    assert_eq!(direct_outline["bookmarks"], expected_direct_bookmarks);
    assert_eq!(
        metadata_command(Op::ReadPageSizesSidecar, &input, Some(&sizes)),
        geometry
    );
    assert_eq!(
        metadata_command(Op::ParseAnnotationsToSink, &input, Some(&annotations)),
        parsed
    );
    assert_eq!(
        metadata_command(Op::AnnotationNameIndex, &input, Some(&index)),
        indexed
    );
    assert_eq!(
        metadata_command(Op::Conformance, &input, None),
        serde_json::json!({
            "isSigned": false, "isEncrypted": false, "isTagged": false,
            "hasAcroForm": false, "hasAcroFormFields": false, "hasXfa": false, "needsRendering": false,
            "pdfaLevel": null, "pdfaMetadataReason": "absent",
        })
    );
    let next = document.add_object(dictionary! {"Title" => Object::string_literal("Alias sibling"), "Dest" => vec![Object::Reference(first), Object::Name(b"Fit".to_vec())]});
    let destinations = document.add_object(dictionary! {"Names" => vec![Object::string_literal("AliasTarget"), Object::Array(vec![Object::Reference(second), Object::Name(b"Fit".to_vec())])]});
    let shared_names = document.add_object(dictionary! {
        "Dests" => destinations, "Title" => Object::string_literal("Alias target"),
        "Dest" => Object::Name(b"AliasTarget".to_vec()), "Next" => next,
    });
    let alias_outlines = document.add_object(dictionary! {"First" => shared_names});
    for outlines in [
        Object::Reference(alias_outlines),
        Object::Dictionary(dictionary! {"First" => shared_names}),
    ] {
        document
            .get_dictionary_mut(root)
            .unwrap()
            .set("Outlines", outlines);
        document
            .get_dictionary_mut(root)
            .unwrap()
            .set("Names", shared_names);
        base.save(
            &document,
            &input,
            STRUCTURAL_METADATA_STREAM_BYTES,
            &[
                root,
                label,
                next,
                destinations,
                shared_names,
                alias_outlines,
            ],
        );
        let catalog = metadata_command(Op::ReadCatalog, &input, None);
        assert_eq!(catalog["bookmarks"][0]["title"], "Alias target");
        assert_eq!(catalog["bookmarks"][0]["pageIndex"], 1);
        assert_eq!(catalog["bookmarks"][1]["title"], "Alias sibling");
        assert_eq!(catalog["bookmarks"][1]["pageIndex"], 0);
    }
}

#[test]
fn selected_and_complete_metadata_values_keep_object_resource_limits() {
    let input = temporary_path("metadata-limits", "pdf");
    let output = temporary_path("metadata-limits", "jsonl");
    let _cleanup = RemoveOnDrop(vec![input.clone(), output.clone()]);
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let annotation = document.add_object(Object::Null);
    let page = document.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "Annots" => vec![Object::Reference(annotation)],
    });
    document.set_object(
        pages,
        dictionary! {"Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1},
    );
    let root = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
    document.trailer.set("Root", root);
    let base = MetadataFixtureBase::serialize(&mut document);

    for elements in [false, true] {
        let payload = if elements {
            b"1 ".repeat(1_100_000)
        } else {
            vec![b'x'; 33 * 1024 * 1024]
        };
        for managed in [false, true] {
            base.write_variant(
                &input,
                STRUCTURAL_METADATA_STREAM_BYTES,
                document.max_id + 1,
                &[annotation],
                |file, _| {
                    // Managed notes must read private values for their recovery graph.
                    let prefix = if managed {
                        "<< /Subtype /Text /Vendor "
                    } else {
                        "<< /Subtype "
                    };
                    let (subtype_open, subtype_close, name_open, name_close) = if elements {
                        ("[", "]", "[", "]")
                    } else {
                        ("/", "", "(", ")")
                    };
                    write!(file, "{prefix}{subtype_open}").unwrap();
                    file.write_all(&payload).unwrap();
                    write!(file, "{subtype_close} /NM {name_open}").unwrap();
                    file.write_all(&payload).unwrap();
                    write!(file, "{name_close} >>").unwrap();
                },
            );
            let result = requests::run(
                Op::ParseAnnotationsToSink,
                &[&input],
                Some(&output),
                0,
                &[],
                "D:20260830130000Z".as_bytes(),
            );
            assert!(!result.is_ok());
            let error: Value = serde_json::from_slice(&result.error).unwrap();
            assert_eq!(error["code"], "too-large");
            let ceiling = if elements {
                "2000000-value ceiling"
            } else {
                "67108864-byte ceiling"
            };
            assert!(
                error["message"].as_str().unwrap().contains(ceiling),
                "{error}"
            );
            assert!(!output.exists());
        }
    }
}

/// A name written with #00 reads as a NUL byte, as lopdf reads it, at every
/// size, and no literal #00 reaches a key or a name.
#[test]
fn nul_escaped_names_in_a_managed_note_keep_their_reader_view_through_save_and_undo() {
    fn read_note(input: &Path, output: &Path) -> (u64, String, lopdf::Dictionary) {
        let parsed = metadata_command(Op::ParseAnnotationsToSink, input, Some(output));
        let note = parsed[1]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == "note")
            .unwrap()
            .clone();
        let recovery = note["recoveryData"].as_str().unwrap().to_string();
        let bytes: Vec<u8> = recovery
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect();
        let graph = Document::load_mem(&bytes).unwrap();
        let root = graph.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let dictionary = graph.get_dictionary(root).unwrap().clone();
        (note["objectNumber"].as_u64().unwrap(), recovery, dictionary)
    }
    fn save(input: &Path, mutations: &Path, json: Value) {
        fs::write(mutations, serde_json::to_vec(&json).unwrap()).unwrap();
        let result = requests::mutations(input, input, mutations, "D:20260830140000Z", None);
        assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    }
    for stream_bytes in [0, 20 * 1024 * 1024, 512 * 1024 * 1024 + 1] {
        let input = temporary_path("nul-name-note", "pdf");
        let output = temporary_path("nul-name-note", "jsonl");
        let mutations = temporary_path("nul-name-note", "json");
        let _cleanup = RemoveOnDrop(vec![input.clone(), output.clone(), mutations.clone()]);
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let page = document.new_object_id();
        let mut note = dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "P" => page,
            "Rect" => vec![20.into(), 20.into(), 40.into(), 40.into()],
            "NM" => Object::string_literal("nul-name-note"),
            "Contents" => Object::string_literal("A note with NUL names"),
            "Vendor" => Object::Name(b"A\0B".to_vec()),
        };
        note.set(b"Managed\0Key".to_vec(), Object::string_literal("kept"));
        let note = document.add_object(note);
        document.set_object(
            page,
            dictionary! {
                "Type" => "Page", "Parent" => pages, "Annots" => vec![Object::Reference(note)],
                "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            },
        );
        document.set_object(
            pages,
            dictionary! {"Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1},
        );
        let root = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
        document.trailer.set("Root", root);
        if stream_bytes == 0 {
            document.save(&input).unwrap();
        } else {
            save_metadata_fixture(&mut document, &input, stream_bytes);
        }
        let assert_reader_view = |dictionary: &lopdf::Dictionary| {
            let keys = dictionary
                .iter()
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>();
            assert!(
                keys.iter()
                    .all(|key| !key.windows(3).any(|part| part == b"#00")),
                "{keys:?}"
            );
            assert_eq!(
                dictionary.get(b"Managed\0Key").unwrap(),
                &Object::string_literal("kept")
            );
            assert_eq!(
                dictionary.get(b"Vendor").unwrap().as_name().unwrap(),
                b"A\0B"
            );
        };
        let (object_number, recovery, source) = read_note(&input, &output);
        assert_reader_view(&source);

        save(
            &input,
            &mutations,
            serde_json::json!({"deletes": [{"pageIndex": 0, "objectNumber": object_number, "generationNumber": 0}]}),
        );
        save(
            &input,
            &mutations,
            serde_json::json!({"notes": [{
                "recoveryData": recovery, "pageIndex": 0, "stableKey": "nul-name-note",
                "text": "A note with NUL names", "author": null, "color": null, "createdAt": null,
                "markerRect": {"left": 0.2, "top": 0.6, "width": 0.2, "height": 0.2},
            }]}),
        );
        let (restored_number, _, restored) = read_note(&input, &output);
        assert_ne!(restored_number, object_number);
        assert_reader_view(&restored);
    }
}

#[test]
fn conformance_keeps_unreachable_signatures_and_validates_optional_catalog_dictionaries() {
    let input = temporary_path("metadata-conformance", "pdf");
    let _cleanup = RemoveOnDrop(vec![input.clone()]);
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let page = document.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
    });
    document.set_object(
        pages,
        dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1,
        },
    );
    let signature = document.add_object(dictionary! {"Type" => "Sig", "ByteRange" => vec![0.into(), 1.into(), 2.into(), 3.into()], "Contents" => Object::string_literal("signature")});
    let root = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages, "AcroForm" => dictionary! {"XFA" => Object::string_literal("XFA payload")}, "StructTreeRoot" => dictionary! {}});
    document.trailer.set("Root", root);
    document.save(&input).unwrap();
    let facts = metadata_command(Op::Conformance, &input, None);
    assert_eq!(facts["isSigned"], true);
    assert_eq!(facts["hasAcroForm"], true);
    assert_eq!(facts["hasXfa"], true);
    assert_eq!(facts["isTagged"], true);
    document.objects.remove(&signature);
    for witness in [
        dictionary! {"ByteRange" => vec![0.into(), 1.into(), 2.into(), 3.into()], "Contents" => Object::string_literal("root signature")},
        dictionary! {"V" => dictionary! {"Type" => "Sig"}},
    ] {
        for (key, value) in witness.iter() {
            document
                .get_dictionary_mut(root)
                .unwrap()
                .set(key.as_slice(), value.clone());
        }
        document.save(&input).unwrap();
        assert_eq!(
            metadata_command(Op::Conformance, &input, None),
            serde_json::json!({
                "isSigned": true, "isEncrypted": false, "isTagged": true,
                "hasAcroForm": true, "hasAcroFormFields": false, "hasXfa": true, "needsRendering": false,
                "pdfaLevel": null, "pdfaMetadataReason": "absent",
            })
        );
        for key in [b"ByteRange".as_slice(), b"Contents", b"V"] {
            document.get_dictionary_mut(root).unwrap().remove(key);
        }
    }
    document.add_object(dictionary! {"FT" => "Sig"});
    document.add_object(dictionary! {"V" => Object::Reference((999_999, 0))});
    document.save(&input).unwrap();
    assert_eq!(
        metadata_command(Op::Conformance, &input, None)["isSigned"],
        false
    );
    document
        .get_dictionary_mut(root)
        .unwrap()
        .set("AcroForm", 7);
    document.save(&input).unwrap();
    let bad_acroform = metadata_command(Op::Conformance, &input, None);
    assert_eq!(bad_acroform["hasAcroForm"], false);
    assert_eq!(bad_acroform["hasXfa"], false);
    assert_eq!(bad_acroform["isTagged"], true);
    document
        .get_dictionary_mut(root)
        .unwrap()
        .remove(b"AcroForm");
    document.save(&input).unwrap();
    // Conformance reads clean PDFs via SourcePdf without loading libqpdf.
    let facts_without_libqpdf = metadata_command(Op::Conformance, &input, None);
    assert_eq!(facts_without_libqpdf["isSigned"], false);
    assert_eq!(facts_without_libqpdf["hasAcroForm"], false);

    let damaged_title = document.add_object(Stream::new(dictionary! {}, Vec::new()));
    let outline = document.add_object(dictionary! {"Title" => damaged_title, "Dest" => vec![Object::Reference(page), Object::Name(b"Fit".to_vec())]});
    document
        .get_dictionary_mut(root)
        .unwrap()
        .set("Outlines", dictionary! {"First" => outline});
    for stream_bytes in [20 * 1024 * 1024, 512 * 1024 * 1024 + 1] {
        save_metadata_fixture(&mut document, &input, stream_bytes);
        let mut bytes = Vec::new();
        fs::File::open(&input)
            .unwrap()
            .take(64 * 1024)
            .read_to_end(&mut bytes)
            .unwrap();
        let length = bytes
            .windows(b"/Length 0".len())
            .position(|part| part == b"/Length 0")
            .unwrap();
        // Keep the xref offsets valid while making this relevant stream damaged.
        let mut file = OpenOptions::new().write(true).open(&input).unwrap();
        file.seek(SeekFrom::Start(length as u64)).unwrap();
        file.write_all(b"/Length 5").unwrap();
        drop(file);
        drop(bytes);
        let result = requests::run(Op::ReadCatalog, &[&input], None, 0, &[], b"");
        // The indexed reader finds the damaged stream's end at its
        // endstream, at either size.
        assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
        let catalog: Value = serde_json::from_slice(&result.data).unwrap();
        assert_eq!(catalog["bookmarks"][0]["title"], "Untitled");
        // Conformance intentionally uses qpdf recovery, including above the
        // eager ceiling, and keeps the facts available despite this warning.
        let facts = metadata_command(Op::Conformance, &input, None);
        assert_eq!(facts["isSigned"], false);
        assert_eq!(facts["isTagged"], true);
    }
}

fn parse_annotation_sidecar(pdf: &Path) -> (Value, Vec<Value>) {
    let sidecar = temporary_path("unreadable-sidecar", "jsonl");
    let _cleanup = RemoveOnDrop(vec![sidecar.clone()]);
    let result = requests::run(
        Op::ParseAnnotationsToSink,
        &[pdf],
        Some(sidecar.as_ref()),
        0,
        &[],
        b"D:20260830130000Z",
    );
    assert!(
        result.is_ok(),
        "expected tolerant parse to succeed: {}",
        String::from_utf8_lossy(&result.error)
    );
    let text = String::from_utf8(
        read_file_bounded(&sidecar, 32 * 1024 * 1024, "annotation parse sidecar").unwrap(),
    )
    .unwrap();
    let mut lines = text.lines();
    let header: Value = serde_json::from_str(lines.next().expect("header")).unwrap();
    let mut entries = Vec::new();
    for line in lines {
        let chunk: Value = serde_json::from_str(line).unwrap();
        entries.extend(chunk["entries"].as_array().unwrap().iter().cloned());
    }
    (header, entries)
}

/// Builds a 3-page PDF where page 1 has a readable note ("good-page-note"),
/// page 2 is mutated by `corrupt_page_two`, and page 3 is a plain readable page.
fn build_three_page_pdf_with_bad_page_two(
    label: &str,
    corrupt_page_two: impl FnOnce(&mut Document, ObjectId, ObjectId, ObjectId),
) -> PathBuf {
    let path = temporary_path(label, "pdf");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let good_note = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => vec![10.into(), 20.into(), 30.into(), 40.into()],
        "NM" => Object::string_literal("good-page-note"),
        "Contents" => Object::string_literal("Readable comment on page 1"),
    });
    let page1_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Resources" => dictionary! {},
        "Annots" => vec![Object::Reference(good_note)],
    });
    let page2_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Resources" => dictionary! {},
    });
    let page3_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Resources" => dictionary! {},
    });
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![
                Object::Reference(page1_id),
                Object::Reference(page2_id),
                Object::Reference(page3_id),
            ],
            "Count" => 3,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    corrupt_page_two(&mut document, pages_id, page2_id, page3_id);
    document.save(&path).unwrap();
    path
}

fn build_one_page_insert_source(label: &str) -> PathBuf {
    let path = temporary_path(label, "pdf");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Resources" => dictionary! {},
    });
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    document.save(&path).unwrap();
    path
}

/// Checks the safety rule for page operations on a PDF with an unreadable page 2:
/// every page operation on another page either preserves the unreadable page
/// (and its sentinel annotation/payload if any) intact OR refuses cleanly.
fn assert_page_ops_preserve_or_refuse(
    pdf: &Path,
    insert_source: &Path,
    must_succeed: bool,
    check_preserved: impl Fn(&Path, usize),
) {
    let refused = |out: &Path, error: &[u8]| {
        let reason = String::from_utf8_lossy(error).to_lowercase();
        assert!(!must_succeed, "valid page data must survive: {reason}");
        assert!(!out.exists(), "failed operation published {out:?}");
        assert!(
            [
                "annots",
                "page tree",
                "pagetree",
                "page-tree",
                "missing object",
                "not found",
                "unresolved",
                "dereference",
                "reference",
                "rotate",
                "rotation",
                "cyclic",
                "cycle"
            ]
            .iter()
            .any(|cause| reason.contains(cause)),
            "unexpected refusal: {reason}"
        );
    };
    // 1. Rotate page 1 (saveMutations with pageRotations)
    let rot_out = temporary_path("unreadable-rotate", "pdf");
    let _c1 = RemoveOnDrop(vec![rot_out.clone()]);
    let rot_payload = br#"{"pageRotations":[{"pageIndex":0,"angle":90}]}"#;
    let rot = requests::run(
        Op::SaveMutations,
        &[pdf],
        Some(rot_out.as_ref()),
        0,
        &[],
        rot_payload,
    );
    if rot.is_ok() {
        check_preserved(&rot_out, 1);
    } else {
        refused(&rot_out, &rot.error);
    }

    // 2. Reorder pages: [3, 1, 2] -> old page 2 moves to 0-based index 2
    let reorder_out = temporary_path("unreadable-reorder", "pdf");
    let _c2 = RemoveOnDrop(vec![reorder_out.clone()]);
    let reorder = requests::run(
        Op::ReorderPages,
        &[pdf],
        Some(reorder_out.as_ref()),
        0,
        &[3, 1, 2],
        b"",
    );
    if reorder.is_ok() {
        check_preserved(&reorder_out, 2);
    } else {
        refused(&reorder_out, &reorder.error);
    }

    // 3. Insert a page after page 3 -> old page 2 stays at 0-based index 1
    let insert_out = temporary_path("unreadable-insert", "pdf");
    let _c3 = RemoveOnDrop(vec![insert_out.clone()]);
    let insert = requests::run(
        Op::InsertPages,
        &[pdf, insert_source],
        Some(insert_out.as_ref()),
        3,
        &[],
        b"",
    );
    if insert.is_ok() {
        check_preserved(&insert_out, 1);
    } else {
        refused(&insert_out, &insert.error);
    }

    // 4. Delete page 3 -> old page 2 stays at 0-based index 1
    let delete_out = temporary_path("unreadable-delete", "pdf");
    let _c4 = RemoveOnDrop(vec![delete_out.clone()]);
    let delete = requests::run(
        Op::DeletePages,
        &[pdf],
        Some(delete_out.as_ref()),
        0,
        &[3],
        b"",
    );
    if delete.is_ok() {
        check_preserved(&delete_out, 1);
    } else {
        refused(&delete_out, &delete.error);
    }
}

#[test]
fn unreadable_page_shared_annotation_descendant_marks_both_owners() {
    let path =
        build_three_page_pdf_with_bad_page_two("shared-bad-annotation", |doc, _, second, third| {
            let missing = doc.new_object_id();
            let shared = doc.add_object(dictionary! { "Private" => missing });
            doc.catalog_mut().unwrap().set("AcroForm", shared);
            for page in [second, third] {
                let annotation = doc.add_object(dictionary! {
                    "Subtype" => "Text", "Contents" => Object::string_literal("Still here"),
                    "Rect" => vec![1.into(), 1.into(), 10.into(), 10.into()],
                    "Private" => shared,
                });
                doc.get_dictionary_mut(page)
                    .unwrap()
                    .set("Annots", vec![Object::Reference(annotation)]);
            }
        });
    let _cleanup = RemoveOnDrop(vec![path.clone()]);
    let (header, entries) = parse_annotation_sidecar(&path);
    assert_eq!(header["unreadablePages"], serde_json::json!([1, 2]));
    assert!(entries.iter().any(|e| e["name"] == "good-page-note"));
}

#[test]
fn unreadable_page_causes_skip_only_that_page_and_page_ops_never_silently_drop_it() {
    let insert_src = build_one_page_insert_source("unreadable-insert-src");
    let _clean_insert = RemoveOnDrop(vec![insert_src.clone()]);

    // Cause 1a: unreadable page object (dangling leaf in /Pages /Kids).
    let dangling_page_pdf = build_three_page_pdf_with_bad_page_two(
        "unreadable-dangling-page",
        |doc, pages_id, page2_id, _| {
            doc.objects.remove(&page2_id);
            let _ = pages_id;
        },
    );
    let _c1a = RemoveOnDrop(vec![dangling_page_pdf.clone()]);
    let (header, entries) = parse_annotation_sidecar(&dangling_page_pdf);
    assert_eq!(header["pageCount"], 3);
    assert_eq!(header["unreadablePages"], serde_json::json!([1]));
    assert!(entries.iter().any(|e| e["name"] == "good-page-note"));
    assert_page_ops_preserve_or_refuse(
        &dangling_page_pdf,
        &insert_src,
        false,
        |out, expected_idx| {
            let (h, _) = parse_annotation_sidecar(out);
            assert_eq!(h["unreadablePages"], serde_json::json!([expected_idx]));
        },
    );

    // Cause 1b: unreadable /Annots on page 2 (non-array value).
    let bad_annots_pdf =
        build_three_page_pdf_with_bad_page_two("unreadable-bad-annots", |doc, _, page2_id, _| {
            doc.get_dictionary_mut(page2_id)
                .unwrap()
                .set("Annots", Object::Integer(7));
        });
    let _c1b = RemoveOnDrop(vec![bad_annots_pdf.clone()]);
    let (header, entries) = parse_annotation_sidecar(&bad_annots_pdf);
    assert_eq!(header["pageCount"], 3);
    assert_eq!(header["unreadablePages"], serde_json::json!([1]));
    assert!(entries.iter().any(|e| e["name"] == "good-page-note"));
    assert_page_ops_preserve_or_refuse(&bad_annots_pdf, &insert_src, false, |out, expected_idx| {
        let reloaded = Document::load(out).unwrap();
        let page_id = *reloaded
            .get_pages()
            .get(&(expected_idx as u32 + 1))
            .unwrap();
        assert_eq!(
            reloaded
                .get_dictionary(page_id)
                .unwrap()
                .get(b"Annots")
                .unwrap(),
            &Object::Integer(7)
        );
    });

    // Cause 2: unresolvable page box / rotation on page 2 (cyclic /Rotate reference + annotation).
    let bad_rotation_pdf =
        build_three_page_pdf_with_bad_page_two("unreadable-bad-rotation", |doc, _, page2_id, _| {
            let cyc_a = doc.new_object_id();
            let cyc_b = doc.new_object_id();
            doc.set_object(cyc_a, Object::Reference(cyc_b));
            doc.set_object(cyc_b, Object::Reference(cyc_a));
            let sentinel = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
                "NM" => Object::string_literal("sentinel-bad-rotate"),
                "Contents" => Object::string_literal("Must not be lost"),
            });
            let p2 = doc.get_dictionary_mut(page2_id).unwrap();
            p2.set("Rotate", Object::Reference(cyc_a));
            p2.set("Annots", vec![Object::Reference(sentinel)]);
        });
    let _c2 = RemoveOnDrop(vec![bad_rotation_pdf.clone()]);
    let (header, entries) = parse_annotation_sidecar(&bad_rotation_pdf);
    assert_eq!(header["unreadablePages"], serde_json::json!([1]));
    assert!(entries.iter().any(|e| e["name"] == "good-page-note"));
    assert_page_ops_preserve_or_refuse(
        &bad_rotation_pdf,
        &insert_src,
        false,
        |out, expected_idx| {
            let reloaded = Document::load(out).unwrap();
            let page_id = *reloaded
                .get_pages()
                .get(&(expected_idx as u32 + 1))
                .unwrap();
            let annots = reloaded
                .get_dictionary(page_id)
                .unwrap()
                .get(b"Annots")
                .unwrap()
                .as_array()
                .unwrap();
            let annot_id = annots[0].as_reference().unwrap();
            let nm = reloaded
                .get_dictionary(annot_id)
                .unwrap()
                .get(b"NM")
                .unwrap()
                .as_str()
                .unwrap();
            assert_eq!(nm, b"sentinel-bad-rotate");
        },
    );

    // Cause 3: unreadable /IRT relationship on page 2 (cyclic /IRT reference chain),
    // while a readable sibling note on page 2 AND page 1's note both survive.
    let bad_irt_pdf =
        build_three_page_pdf_with_bad_page_two("unreadable-bad-irt", |doc, _, page2_id, _| {
            let cyc_a = doc.new_object_id();
            let cyc_b = doc.new_object_id();
            doc.set_object(cyc_a, Object::Reference(cyc_b));
            doc.set_object(cyc_b, Object::Reference(cyc_a));
            let bad_annot = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
                "NM" => Object::string_literal("sentinel-bad-irt"),
                "IRT" => Object::Reference(cyc_a),
            });
            let sibling_annot = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => vec![40.into(), 10.into(), 60.into(), 30.into()],
                "NM" => Object::string_literal("page2-good-sibling"),
                "Contents" => Object::string_literal("Sibling on page 2"),
            });
            doc.get_dictionary_mut(page2_id).unwrap().set(
                "Annots",
                vec![
                    Object::Reference(bad_annot),
                    Object::Reference(sibling_annot),
                ],
            );
        });
    let _c3 = RemoveOnDrop(vec![bad_irt_pdf.clone()]);
    let (header, entries) = parse_annotation_sidecar(&bad_irt_pdf);
    assert_eq!(header["unreadablePages"], serde_json::json!([1]));
    assert!(entries.iter().any(|e| e["name"] == "good-page-note"));
    assert!(entries.iter().any(|e| e["name"] == "page2-good-sibling"));
    assert_page_ops_preserve_or_refuse(&bad_irt_pdf, &insert_src, false, |out, expected_idx| {
        let reloaded = Document::load(out).unwrap();
        let page_id = *reloaded
            .get_pages()
            .get(&(expected_idx as u32 + 1))
            .unwrap();
        let annots = reloaded
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        let has_sentinel = annots.iter().any(|item| {
            item.as_reference()
                .ok()
                .and_then(|id| reloaded.get_dictionary(id).ok())
                .and_then(|d| d.get(b"NM").ok())
                .and_then(|v| v.as_str().ok())
                == Some(b"sentinel-bad-irt".as_slice())
        });
        assert!(has_sentinel, "sentinel-bad-irt must remain untouched");
    });

    // Cause 5: page 2 exceeds MAX_PAGE_ANNOTATIONS (100_001 entries in /Annots).
    let too_many_pdf = build_three_page_pdf_with_bad_page_two(
        "unreadable-too-many-annots",
        |doc, _, page2_id, _| {
            let sentinel = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
                "NM" => Object::string_literal("sentinel-over-cap"),
                "Contents" => Object::string_literal("Over-cap page annotation"),
            });
            let mut many = Vec::with_capacity(100_001);
            many.push(Object::Reference(sentinel));
            many.resize(100_001, Object::Null);
            doc.get_dictionary_mut(page2_id)
                .unwrap()
                .set("Annots", many);
        },
    );
    let _c5 = RemoveOnDrop(vec![too_many_pdf.clone()]);
    let (header, entries) = parse_annotation_sidecar(&too_many_pdf);
    assert_eq!(header["unreadablePages"], serde_json::json!([1]));
    assert!(entries.iter().any(|e| e["name"] == "good-page-note"));
    assert_page_ops_preserve_or_refuse(&too_many_pdf, &insert_src, true, |out, expected_idx| {
        let reloaded = Document::load(out).unwrap();
        let page_id = *reloaded
            .get_pages()
            .get(&(expected_idx as u32 + 1))
            .unwrap();
        let annots = reloaded
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(annots.len(), 100_001);
        let annot_id = annots[0].as_reference().unwrap();
        let nm = reloaded
            .get_dictionary(annot_id)
            .unwrap()
            .get(b"NM")
            .unwrap()
            .as_str()
            .unwrap();
        assert_eq!(nm, b"sentinel-over-cap");
    });
}
