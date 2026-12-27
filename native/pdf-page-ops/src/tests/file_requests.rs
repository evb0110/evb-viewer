use crate::{
    append_native_mutations_to_bytes, collect_parsed_annotations,
    get_browser_page_geometry_from_bytes, get_page_annots,
    hydrate_text_box_original_appearances_from_source, parse_mutation_payload, pdf_string_to_text,
    read_annotation_name, sha256_hex, validate_pdf_date, validate_recovery_image, ByteSource,
    FileOperation, FileRequest, FileRequestIo, FileRequestRunner, NativeMutationBytesResult,
    PdfAnnotationParseEntry, PdfObjectSource, Result, SourcePdf, ANNOTATION_PARSE_FORMAT,
    ANNOTATION_PARSE_SCHEMA_VERSION, MAX_PASSWORD_BYTES,
};
use base64::Engine;
use evb_native_support::NativeErrorCode;
use lopdf::{
    dictionary, Dictionary, Document, EncryptionState, EncryptionVersion, Object, ObjectId,
    Permissions, Stream, StringFormat,
};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::Rc,
};

#[derive(Clone)]
struct MemoryHost {
    sources: Rc<Vec<Vec<u8>>>,
    sink: Rc<RefCell<Vec<u8>>>,
    sink_writes: Rc<Cell<usize>>,
    source_bytes_read: Rc<Cell<u64>>,
    corrupt_sink_read_at: Option<u64>,
}

impl MemoryHost {
    fn new(sources: Vec<Vec<u8>>) -> Self {
        Self {
            sources: Rc::new(sources),
            sink: Rc::new(RefCell::new(Vec::new())),
            sink_writes: Rc::new(Cell::new(0)),
            source_bytes_read: Rc::new(Cell::new(0)),
            corrupt_sink_read_at: None,
        }
    }

    fn source_bytes_read(&self) -> u64 {
        self.source_bytes_read.get()
    }

    fn sink_bytes(&self) -> Vec<u8> {
        self.sink.borrow().clone()
    }
}

impl FileRequestIo for MemoryHost {
    fn source_len(&self, index: u32) -> io::Result<u64> {
        self.sources
            .get(index as usize)
            .map(|source| source.len() as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing source"))
    }

    fn source_read(&self, index: u32, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let source = self
            .sources
            .get(index as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing source"))?;
        source.as_slice().read_at(offset, buffer)?;
        self.source_bytes_read.set(
            self.source_bytes_read
                .get()
                .saturating_add(buffer.len() as u64),
        );
        Ok(())
    }

    fn sink_write(&self, offset: u64, buffer: &[u8]) -> io::Result<()> {
        self.sink_writes.set(self.sink_writes.get() + 1);
        let mut sink = self.sink.borrow_mut();
        if sink.is_empty() && offset > 0 {
            let base = self
                .sources
                .first()
                .ok_or_else(|| io::Error::other("no base source for append"))?;
            assert_eq!(offset, base.len() as u64);
            sink.extend_from_slice(base);
        }
        let start = offset as usize;
        let end = start + buffer.len();
        if sink.len() < end {
            sink.resize(end, 0);
        }
        sink[start..end].copy_from_slice(buffer);
        Ok(())
    }

    fn sink_read(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let sink = self.sink.borrow();
        let start = offset as usize;
        buffer.copy_from_slice(&sink[start..start + buffer.len()]);
        if let Some(target) = self.corrupt_sink_read_at {
            let end = offset + buffer.len() as u64;
            if target >= offset && target < end {
                buffer[(target - offset) as usize] ^= 0xff;
            }
        }
        Ok(())
    }
}

fn test_pdf_bytes() -> Vec<u8> {
    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
    });
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).expect("serialize test PDF");
    bytes
}

fn ocr_text_layer_bytes(base: &[u8], instructions: &str, page_layers: &[&[u8]]) -> Result<Vec<u8>> {
    let mut saved = base.to_vec();
    crate::ocr_text_layer_to_source(
        base,
        base.len() as u64,
        instructions.as_bytes(),
        |index| {
            page_layers
                .get(index)
                .map(|page| page.to_vec())
                .ok_or_else(|| {
                    "ocr-text-layer names an OCR page layer the request does not carry".into()
                })
        },
        |revision| {
            saved.extend_from_slice(revision);
            Ok(revision.to_vec())
        },
    )?;
    Ok(saved)
}

fn save_mutations(
    input: &[u8],
    payload: &[u8],
    original: Option<&[u8]>,
) -> Result<NativeMutationBytesResult> {
    let (mut mutations, modified_at) = parse_mutation_payload(payload)?;
    if let Some(original) = original {
        hydrate_text_box_original_appearances_from_source(
            &mut mutations.text_boxes,
            SourcePdf::open(original, original.len() as u64)?,
        )?;
    }
    append_native_mutations_to_bytes(input, &mutations, &modified_at)
}

fn assert_too_large(error: Box<dyn std::error::Error>) {
    assert_eq!(
        error
            .downcast_ref::<evb_native_support::NativeError>()
            .unwrap()
            .code,
        NativeErrorCode::TooLarge
    );
}

#[test]
fn merge_keeps_imported_mid_page_bookmark_positions() {
    let mut document = Document::load_mem(&test_pdf_bytes()).unwrap();
    let page_id = *document.get_pages().get(&1).unwrap();
    let outlines_id = document.new_object_id();
    let bookmark_id = document.add_object(dictionary! {
        "Title" => Object::string_literal("Section"),
        "Parent" => outlines_id,
        "Dest" => vec![Object::Reference(page_id), Object::Name(b"FitH".to_vec()), 75.into()],
    });
    document.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines", "First" => bookmark_id, "Last" => bookmark_id, "Count" => 1,
        },
    );
    document.catalog_mut().unwrap().set("Outlines", outlines_id);
    let mut source = Vec::new();
    document.save_to(&mut source).unwrap();
    let host = MemoryHost::new(vec![source.clone(), source]);
    let runner = FileRequestRunner::new(host.clone());
    let report = runner
        .execute(FileRequest {
            operation: FileOperation::MergePages,
            source_count: 2,
            after_page: 0,
            pages: &[],
            payload: &[],
        })
        .unwrap();
    assert_eq!(report.page_count, 2);
    let saved = Document::load_mem(&host.sink_bytes()).unwrap();
    let outlines = saved
        .get_dictionary(
            saved
                .catalog()
                .unwrap()
                .get(b"Outlines")
                .unwrap()
                .as_reference()
                .unwrap(),
        )
        .unwrap();
    let first_id = outlines.get(b"First").unwrap().as_reference().unwrap();
    let first = saved.get_dictionary(first_id).unwrap();
    let second = saved
        .get_dictionary(first.get(b"Next").unwrap().as_reference().unwrap())
        .unwrap();
    for (bookmark, page_number) in [(first, 1), (second, 2)] {
        let dest = bookmark.get(b"Dest").unwrap().as_array().unwrap();
        assert_eq!(
            dest[0].as_reference().unwrap(),
            *saved.get_pages().get(&page_number).unwrap()
        );
        assert_eq!(dest[1].as_name().unwrap(), b"FitH");
        assert_eq!(f64::from(dest[2].as_float().unwrap()), 75.0);
    }
}

#[test]
fn page_structure_edits_verify_written_output_inline() {
    let source = test_pdf_bytes();
    let mut host = MemoryHost::new(vec![source.clone(), source]);
    host.corrupt_sink_read_at = Some(0);
    let runner = FileRequestRunner::new(host);
    let error = runner
        .execute(FileRequest {
            operation: FileOperation::MergePages,
            source_count: 2,
            after_page: 0,
            pages: &[],
            payload: &[],
        })
        .unwrap_err();
    assert!(
        !error.to_string().is_empty(),
        "inline verification must catch corrupted sink output"
    );
}

#[test]
fn noop_print_layout_append_writes_zero_sink_bytes() {
    let host = MemoryHost::new(vec![test_pdf_bytes()]);
    let runner = FileRequestRunner::new(host.clone());
    let report = runner
        .execute(FileRequest {
            operation: FileOperation::PrintLayoutFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: b"single auto",
        })
        .unwrap();
    assert_eq!(report.page_count, 1);
    assert_eq!(host.sink_writes.get(), 0);
    assert!(host.sink_bytes().is_empty());
}

#[test]
fn dangling_annots_prints_normal_and_composed_while_split_and_extract_stay_strict() {
    let build_pdf = |annots: Object, extra: Option<(ObjectId, Object)>| -> Vec<u8> {
        let mut doc = Document::with_version("1.4");
        let pages_id = doc.new_object_id();
        let content_1 = doc.add_object(Stream::new(Dictionary::new(), b"q Q".to_vec()));
        let content_2 = doc.add_object(Stream::new(Dictionary::new(), b"q Q".to_vec()));
        let page_1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_1,
            "Annots" => annots,
        });
        let page_2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_2,
        });
        if let Some((id, object)) = extra {
            doc.objects.insert(id, object);
            doc.max_id = doc.max_id.max(id.0);
        }
        doc.objects.insert(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_1.into(), page_2.into()],
                "Count" => 2,
            }
            .into(),
        );
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    };

    let dangling_pdf = build_pdf(Object::Reference((99, 0)), None);

    // Normal print ("single auto") treats the missing optional /Annots object as empty.
    let normal_host = MemoryHost::new(vec![dangling_pdf.clone()]);
    let normal_report = FileRequestRunner::new(normal_host.clone())
        .execute(FileRequest {
            operation: FileOperation::PrintLayoutFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: b"single auto",
        })
        .unwrap();
    assert_eq!(normal_report.page_count, 2);
    assert_eq!(normal_host.sink_writes.get(), 0);

    // Composed print ("facing auto" and "single portrait") also succeeds with intact sheets.
    let facing_host = MemoryHost::new(vec![dangling_pdf.clone()]);
    let facing_report = FileRequestRunner::new(facing_host.clone())
        .execute(FileRequest {
            operation: FileOperation::PrintLayoutFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: b"facing auto",
        })
        .unwrap();
    assert_eq!(facing_report.page_count, 1);
    let composed = Document::load_mem(&facing_host.sink_bytes()).unwrap();
    assert_eq!(composed.get_pages().len(), 1);

    let portrait_host = MemoryHost::new(vec![dangling_pdf.clone()]);
    let portrait_report = FileRequestRunner::new(portrait_host.clone())
        .execute(FileRequest {
            operation: FileOperation::PrintLayoutFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: b"single portrait",
        })
        .unwrap();
    assert_eq!(portrait_report.page_count, 2);
    assert_eq!(
        Document::load_mem(&portrait_host.sink_bytes())
            .unwrap()
            .get_pages()
            .len(),
        2
    );

    // The shared split/extract annotation reader stays strict on the same dangling /Annots object.
    let dangling_doc = Document::load_mem(&dangling_pdf).unwrap();
    let dangling_page_1 = dangling_doc.get_pages()[&1];
    assert!(crate::read_optional_page_annots(
        &dangling_doc,
        dangling_doc.get_dictionary(dangling_page_1).unwrap(),
    )
    .unwrap()
    .is_none());
    assert!(crate::page_annotation_array(
        &dangling_doc,
        dangling_doc.get_dictionary(dangling_page_1).unwrap(),
    )
    .is_err());
    assert!(
        crate::split_navigation::source_annotation_entries(&dangling_doc, dangling_page_1).is_err()
    );

    // End-to-end split and extract keep the strict /Annots gate (rejecting wrong-type /Annots),
    // and print still rejects wrong-type and cyclic /Annots references.
    let split_payload = serde_json::to_vec(&serde_json::json!({
        "pages": [
            {
                "sourcePageIndex": 0,
                "rotationQuarterTurns": 0,
                "outputs": [{ "cropRect": { "x": 0.0, "y": 0.0, "width": 306.0, "height": 792.0 } }]
            }
        ]
    }))
    .unwrap();
    let wrong_type_pdf = build_pdf(
        Object::Reference((99, 0)),
        Some(((99, 0), Object::Integer(42))),
    );
    let split_err = FileRequestRunner::new(MemoryHost::new(vec![wrong_type_pdf.clone()]))
        .execute(FileRequest {
            operation: FileOperation::SplitPagesFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: &split_payload,
        })
        .unwrap_err();
    assert!(split_err.to_string().contains("Annots"), "{split_err}");

    let extract_err = FileRequestRunner::new(MemoryHost::new(vec![wrong_type_pdf.clone()]))
        .execute(FileRequest {
            operation: FileOperation::ExtractPages,
            source_count: 1,
            after_page: 0,
            pages: &[1],
            payload: &[],
        })
        .unwrap_err();
    assert!(extract_err.to_string().contains("Annots"), "{extract_err}");

    let cyclic_pdf = build_pdf(
        Object::Reference((90, 0)),
        Some(((90, 0), Object::Reference((90, 0)))),
    );
    for bad_pdf in [&wrong_type_pdf, &cyclic_pdf] {
        for payload in [b"single auto".as_slice(), b"facing auto".as_slice()] {
            assert!(
                FileRequestRunner::new(MemoryHost::new(vec![bad_pdf.clone()]))
                    .execute(FileRequest {
                        operation: FileOperation::PrintLayoutFile,
                        source_count: 1,
                        after_page: 0,
                        pages: &[],
                        payload,
                    })
                    .is_err()
            );
        }
    }
}

fn word_page_layer(words: &str) -> Vec<u8> {
    let words = words
        .split(' ')
        .enumerate()
        .map(|(index, word)| {
            let left = 10 + index as i64 * 60;
            serde_json::json!({
                "text": word,
                "bbox": [left, 40, left + 50, 52],
                "direction": "ltr",
                "spaceAfter": true,
            })
        })
        .collect::<Vec<_>>();
    serde_json::to_vec(&serde_json::json!({
        "rasterWidthPx": 200,
        "rasterHeightPx": 100,
        "blocks": [{"lines": [{"bbox": [10, 40, 190, 52], "direction": "ltr", "words": words}]}],
    }))
    .unwrap()
}

fn ocr_base_pdf() -> Vec<u8> {
    let mut document = Document::load_mem(&test_pdf_bytes()).unwrap();
    let page_id = *document.get_pages().get(&1).unwrap();
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Resources", dictionary! {});
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

fn ocr_text_visibility(saved: &[u8], with_evb_ocr_text: bool) -> serde_json::Value {
    serde_json::from_slice(
        &crate::ocr_text_visibility_from_source(saved, saved.len() as u64, &[1], with_evb_ocr_text)
            .unwrap(),
    )
    .unwrap()
}

fn evb_layer_text(saved: &[u8]) -> String {
    let report = ocr_text_visibility(saved, true);
    report["pages"][0]["evbOcrLines"]
        .as_array()
        .map(|lines| {
            lines
                .iter()
                .map(|line| line["text"].as_str().unwrap())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[test]
fn ocr_text_layer_appends_only_its_revision() {
    let base = ocr_base_pdf();
    let page = word_page_layer("Recognized");
    let saved = ocr_text_layer_bytes(
        &base,
        r#"{"pages":[{"pageNumber":1,"source":0}]}"#,
        &[&page],
    )
    .unwrap();
    assert!(saved.starts_with(&base));
    assert!(!saved[base.len()..].starts_with(b"%PDF"));
    Document::load_mem(&saved).unwrap();
    assert_eq!(evb_layer_text(&saved), "Recognized");
}

#[test]
fn ocr_text_layer_replaces_the_previous_evb_layer() {
    let first = ocr_base_pdf();
    let layer = |base: &[u8], words: &str| {
        let page = word_page_layer(words);
        ocr_text_layer_bytes(base, r#"{"pages":[{"pageNumber":1,"source":0}]}"#, &[&page]).unwrap()
    };
    let second = layer(&layer(&first, "Earlier"), "Later");
    assert_eq!(evb_layer_text(&second), "Later");
}

#[test]
fn ocr_text_layer_rejects_bad_sources() {
    let base = ocr_base_pdf();
    let page = word_page_layer("Word");
    let missing = ocr_text_layer_bytes(
        &base,
        r#"{"pages":[{"pageNumber":1,"source":1}]}"#,
        &[&page],
    )
    .unwrap_err();
    assert!(missing.to_string().contains("does not carry"), "{missing}");
    let duplicate = ocr_text_layer_bytes(
        &base,
        r#"{"pages":[{"pageNumber":1,"source":0},{"pageNumber":1,"source":0}]}"#,
        &[&page],
    )
    .unwrap_err();
    assert!(duplicate.to_string().contains("unique"), "{duplicate}");
    let empty_page =
        ocr_text_layer_bytes(&base, r#"{"pages":[{"pageNumber":1,"source":0}]}"#, &[b""])
            .unwrap_err();
    assert!(
        empty_page.to_string().contains("between 1 and"),
        "{empty_page}"
    );
}

#[test]
fn ocr_text_visibility_reports_the_layer_the_writer_added() {
    let base = ocr_base_pdf();
    let page = word_page_layer("Visible");
    let saved = ocr_text_layer_bytes(
        &base,
        r#"{"pages":[{"pageNumber":1,"source":0}]}"#,
        &[&page],
    )
    .unwrap();
    let report = ocr_text_visibility(&saved, true);
    let page = &report["pages"][0];
    assert_eq!(page["pageNumber"], 1);
    assert_eq!(page["evbOcrLayer"], true);
    assert_eq!(page["evbOcrLines"][0]["text"], "Visible");
}

#[test]
fn document_writer_stops_at_the_output_cap_with_a_typed_error() {
    let mut document = Document::load_mem(&test_pdf_bytes()).unwrap();
    let error = crate::save_document_to_bytes_with_limit(&mut document, 16).unwrap_err();
    assert_too_large(error);
}

#[test]
fn native_mutation_crop_and_remove_crop_append_incrementally() {
    let input = test_pdf_bytes();
    let crop_payload = br#"{"modifiedAt":"D:20260831150000Z","mutations":{"pageCrops":[{"pageIndex":0,"top":10,"bottom":5,"left":12,"right":8}]}}"#;
    let cropped = save_mutations(&input, crop_payload, None).unwrap();
    assert_eq!(cropped.page_count, 1);
    assert!(cropped.data.starts_with(&input));
    let geometry = get_browser_page_geometry_from_bytes(&cropped.data, 1).unwrap();
    let crop_box = geometry.crop_box.expect("crop box should be set");
    assert_eq!(
        [crop_box.x1, crop_box.y1, crop_box.x2, crop_box.y2],
        [12.0, 5.0, 192.0, 90.0]
    );

    let remove_payload =
        br#"{"modifiedAt":"D:20260831150001Z","mutations":{"pageCropRemovals":[0]}}"#;
    let restored = save_mutations(&cropped.data, remove_payload, None).unwrap();
    assert!(restored.data.starts_with(&cropped.data));
    let restored_geometry = get_browser_page_geometry_from_bytes(&restored.data, 1).unwrap();
    assert!(restored_geometry.crop_box.is_none());

    let bad_payload = br#"{"modifiedAt":"D:20260831150002Z","mutations":{"pageCrops":[{"pageIndex":0,"top":-1,"bottom":0,"left":0,"right":0}]}}"#;
    let error = save_mutations(&input, bad_payload, None)
        .err()
        .expect("negative margin must fail");
    assert!(
        error.to_string().contains("Invalid top crop margin"),
        "{error}"
    );
}

#[test]
fn annotation_parse_read_by_range_returns_the_jsonl_stream() {
    let input = test_pdf_bytes();
    let output =
        crate::annotation_parse_from_source(&input[..], input.len() as u64, 1 << 20).unwrap();
    let payload = String::from_utf8(output).unwrap();
    let header = payload.lines().next().unwrap();
    let header = serde_json::from_str::<serde_json::Value>(header).unwrap();
    assert_eq!(header["format"], ANNOTATION_PARSE_FORMAT);
    assert_eq!(header["schemaVersion"], ANNOTATION_PARSE_SCHEMA_VERSION);
}

#[test]
fn native_mutation_save_appends_text_box_and_returns_identity_proof() {
    let input = test_pdf_bytes();
    let payload = br#"{"modifiedAt":"D:20260831150000Z","mutations":{"textBoxes":[{"pageIndex":0,"stableKey":"wasm-text-box","text":"WASM text box","rect":[10,20,100,60],"rotation":0,"fontSize":16,"color":[17,24,39],"author":"Ada Lovelace","createdAt":1780000000000,"modifiedAt":1780000060000}]}}"#;
    let output = save_mutations(&input, payload, None).unwrap();
    assert_eq!(output.page_count, 1);
    let saved = output.data.as_slice();
    assert!(saved.len() > input.len());
    assert!(saved.starts_with(&input));
    let loaded = Document::load_mem(saved).expect("reload appended mutation output");
    let page_id = loaded.get_pages().values().next().copied().unwrap();
    let annotation_id = get_page_annots(&loaded, page_id)
        .unwrap()
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .find(|object_id| {
            loaded
                .get_dictionary(*object_id)
                .ok()
                .and_then(read_annotation_name)
                .as_deref()
                == Some("wasm-text-box")
        })
        .expect("save should reference the created text box");
    assert_eq!(
        pdf_string_to_text(
            loaded
                .get_dictionary(annotation_id)
                .unwrap()
                .get(b"Contents")
                .unwrap()
        )
        .as_deref(),
        Some("WASM text box")
    );
    let bindings = serde_json::to_value(&output.identity_bindings).unwrap();
    let bindings = bindings.as_array().unwrap();
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0]["annotationId"], "wasm-text-box");
}

#[test]
fn inline_png_save_returns_editable_stamp_and_source_identity() {
    let input = test_pdf_bytes();
    let png = include_bytes!("../../../evb-raster-io/tests/fixtures/rgba8.png");
    let payload = serde_json::to_vec(&serde_json::json!({
        "modifiedAt": "D:20260908120000Z",
        "mutations": { "placedImages": [{
            "pageIndex": 0, "stableKey": "wasm-inline-png", "x": 0.1, "y": 0.1,
            "width": 0.5, "height": 0.5, "mimeType": "image/png",
            "byteLength": png.len(), "sha256": sha256_hex(png),
            "bytesBase64": base64::engine::general_purpose::STANDARD.encode(png)
        }] }
    }))
    .unwrap();
    let output = save_mutations(&input, &payload, None).unwrap();
    let document = Document::load_mem(&output.data).unwrap();
    let entries = collect_parsed_annotations(&document, "D:20260908120000Z").unwrap();
    let stamp = entries
        .iter()
        .find_map(|entry| match entry {
            PdfAnnotationParseEntry::Stamp(stamp) => Some(stamp),
            _ => None,
        })
        .expect("portable PNG is editable after save");
    assert_eq!(stamp.image.sha256, sha256_hex(png));
    assert_eq!(stamp.image.byte_length, png.len() as u64);
    validate_recovery_image(&document, &stamp.image).unwrap();
}

#[test]
fn bookmark_depth_is_admitted_before_materialization() {
    let node = r#"{"title":"Nested","pageIndex":null,"originalDestination":{"sourceTarget":{"num":3,"gen":0},"kind":"Fit","coordinates":[]},"items":["#;
    for depth in [100_000, 64] {
        let flat = format!(
            r#"{{"bookmarks":{{"totalPages":1,"untitledLabel":"Untitled","items":[{}{}]}}}}"#,
            node.repeat(depth),
            "]}".repeat(depth)
        );
        for payload in [
            flat.clone(),
            format!(r#"{{"modifiedAt":"D:20260908120000Z","mutations":{flat}}}"#),
            format!(r#"{{"mutations":{flat},"modified_at":"D:20260908120000Z"}}"#),
        ] {
            let result = parse_mutation_payload(payload.as_bytes());
            if depth == 64 {
                assert!(result.is_ok(), "{}", result.err().unwrap());
            } else {
                let error = result.err().unwrap();
                let native = error
                    .downcast_ref::<evb_native_support::NativeError>()
                    .unwrap();
                assert_eq!(native.code, NativeErrorCode::TooLarge);
                assert!(native.message.contains("64-level admission ceiling"));
            }
        }
    }
}

#[test]
fn native_mutation_dates_require_valid_calendar_and_timezone_values() {
    for value in [
        "D:20260230000000Z",
        "D:20251301000000Z",
        "D:20261201000000+24'00'",
        "D:20261201000000+00'60'",
        "D:20261201240000Z",
        "D:20261201006000Z",
        "D:20261201000060Z",
    ] {
        assert!(
            validate_pdf_date(value).is_err(),
            "calendar-invalid PDF date should be rejected: {value}"
        );
    }
    for value in [
        "D:20260228000000Z",
        "D:20240229000000+23'59'",
        "D:20261201000000",
    ] {
        validate_pdf_date(value).expect("valid PDF date should be accepted");
    }
}

fn encrypt_fixture_bytes(password: &str) -> Vec<u8> {
    encrypt_fixture_bytes_with_page_count(password, 1)
}

fn encrypt_fixture_bytes_with_page_count(password: &str, page_count: usize) -> Vec<u8> {
    let mut document = Document::with_version("1.5");
    document.trailer.set(
        "ID",
        Object::Array(vec![
            Object::String((1u8..=16).collect(), StringFormat::Literal),
            Object::String(((1..=16u8).rev()).collect(), StringFormat::Literal),
        ]),
    );
    let pages_id = document.new_object_id();
    let page_ids = (0..page_count)
        .map(|_| {
            document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            })
        })
        .collect::<Vec<_>>();
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.into_iter().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => page_count as i64,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    encrypt_document(document, password)
}

fn encrypt_document(mut document: Document, password: &str) -> Vec<u8> {
    let encryption_state = EncryptionState::try_from(EncryptionVersion::V2 {
        document: &document,
        owner_password: "test-owner",
        user_password: password,
        key_length: 128,
        permissions: Permissions::all(),
    })
    .expect("build encryption state");
    document
        .encrypt(&encryption_state)
        .expect("encrypt fixture");
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).expect("serialize fixture");
    bytes
}

#[test]
fn decrypt_file_rejects_a_password_above_the_ceiling() {
    let host = MemoryHost::new(vec![test_pdf_bytes()]);
    let runner = FileRequestRunner::new(host);
    let oversized = vec![b'a'; MAX_PASSWORD_BYTES + 1];
    let error = runner
        .execute(FileRequest {
            operation: FileOperation::DecryptFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: &oversized,
        })
        .expect_err("oversized password must fail");
    assert!(error.to_string().contains("password exceeds"), "{error}");
}

#[test]
fn decrypt_file_rewrites_a_user_password_file() {
    let encrypted = encrypt_fixture_bytes("frame-secret");
    let host = MemoryHost::new(vec![encrypted]);
    let runner = FileRequestRunner::new(host.clone());
    let report = runner
        .execute(FileRequest {
            operation: FileOperation::DecryptFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: b"frame-secret",
        })
        .expect("decrypt with the user password");
    let json: serde_json::Value = serde_json::from_slice(&report.data).unwrap();
    assert_eq!(json["outcome"], "rewritten");
    assert_eq!(json["wasEncrypted"], true);
    assert_eq!(json["revision"], 3);
    let decrypted =
        Document::load_mem_with_options(&host.sink_bytes(), lopdf::LoadOptions::default())
            .expect("reload decrypted bytes");
    assert!(!decrypted.was_encrypted());
    assert!(!decrypted.is_encrypted());
    assert_eq!(decrypted.get_pages().len(), 1);
}

#[test]
fn decrypt_file_rewrites_all_pages_for_a_multi_page_file() {
    let encrypted = encrypt_fixture_bytes_with_page_count("frame-secret", 3);
    let host = MemoryHost::new(vec![encrypted]);
    let runner = FileRequestRunner::new(host.clone());
    let report = runner
        .execute(FileRequest {
            operation: FileOperation::DecryptFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: b"frame-secret",
        })
        .expect("decrypt a multi-page PDF");
    let json: serde_json::Value = serde_json::from_slice(&report.data).unwrap();
    assert_eq!(json["outcome"], "rewritten");
    assert_eq!(json["wasEncrypted"], true);
    assert_eq!(json["revision"], 3);
    let decrypted =
        Document::load_mem_with_options(&host.sink_bytes(), lopdf::LoadOptions::default())
            .expect("reload decrypted bytes");
    assert_eq!(decrypted.get_pages().len(), 3);
}

#[test]
fn decrypt_file_reports_needs_password_for_a_wrong_password() {
    let encrypted = encrypt_fixture_bytes("frame-secret");
    let host = MemoryHost::new(vec![encrypted]);
    let runner = FileRequestRunner::new(host);
    let error = runner
        .execute(FileRequest {
            operation: FileOperation::DecryptFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: b"wrong",
        })
        .expect_err("wrong password must fail");
    assert_eq!(
        error
            .downcast_ref::<evb_native_support::NativeError>()
            .expect("typed native error")
            .code,
        NativeErrorCode::NeedsPassword
    );
}

#[test]
fn decrypt_file_is_a_noop_when_not_encrypted() {
    let plaintext = test_pdf_bytes();
    let host = MemoryHost::new(vec![plaintext]);
    let runner = FileRequestRunner::new(host.clone());
    let report = runner
        .execute(FileRequest {
            operation: FileOperation::DecryptFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: b"",
        })
        .expect("decrypt of a plaintext file");
    let json: serde_json::Value = serde_json::from_slice(&report.data).unwrap();
    assert_eq!(json["outcome"], "opened");
    assert_eq!(json["wasEncrypted"], false);
    assert_eq!(host.sink_writes.get(), 0);
    assert!(host.sink_bytes().is_empty());
}

#[test]
fn decrypt_file_reports_unsupported_filter_for_a_public_key_handler() {
    let mut document = Document::with_version("1.5");
    document.trailer.set(
        "ID",
        Object::Array(vec![
            Object::String((1u8..=16).collect(), StringFormat::Literal),
            Object::String(((1..=16u8).rev()).collect(), StringFormat::Literal),
        ]),
    );
    let pages_id = document.new_object_id();
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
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
    let encrypt_dict = dictionary! {
        "Filter" => "Adobe.PubSec",
        "V" => 4,
        "R" => 4,
        "O" => Object::String(vec![0u8; 32], StringFormat::Literal),
        "U" => Object::String(vec![0u8; 32], StringFormat::Literal),
        "P" => -1,
    };
    let encrypt_id = document.add_object(encrypt_dict);
    document
        .trailer
        .set("Encrypt", Object::Reference(encrypt_id));
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).expect("serialize fixture");

    let host = MemoryHost::new(vec![bytes]);
    let runner = FileRequestRunner::new(host);
    let error = runner
        .execute(FileRequest {
            operation: FileOperation::DecryptFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: b"",
        })
        .expect_err("public-key handler must fail");
    assert_eq!(
        error
            .downcast_ref::<evb_native_support::NativeError>()
            .expect("typed native error")
            .code,
        NativeErrorCode::UnsupportedFilter
    );
}

#[test]
fn text_box_appearance_has_no_source_pdf_and_returns_a_reopenable_pdf_and_fit() {
    let payload = br#"{"page":{"view":[0,0,200,100],"rotation":0,"userUnit":1},"textBoxes":[{"textBox":{"pageIndex":0,"stableKey":"wasm-appearance","text":"Small office","rect":[10,10,35,30],"rotation":0,"fontSize":18,"color":[17,24,39]},"source":{"version":1,"rawRD":[1,2,7,12],"borderWidth":0,"staleFill":false}}]}"#;
    let host = MemoryHost::new(Vec::new());
    let runner = FileRequestRunner::new(host.clone());
    let report = runner
        .execute(FileRequest {
            operation: FileOperation::TextBoxAppearance,
            source_count: 0,
            after_page: 0,
            pages: &[],
            payload,
        })
        .unwrap();
    assert_eq!(report.page_count, 1);
    let metadata: serde_json::Value = serde_json::from_slice(&report.data).unwrap();
    assert!(metadata["textBoxes"][0]["fittedFontSize"].as_f64().unwrap() < 18.0);
    assert_eq!(
        metadata["textBoxes"][0]["textBounds"],
        serde_json::json!([11.0, 12.0, 28.0, 18.0])
    );
    let document = Document::load_mem(&host.sink_bytes()).unwrap();
    let annotations = collect_parsed_annotations(&document, "").unwrap();
    assert!(
        matches!(&annotations[0], PdfAnnotationParseEntry::TextBox(value) if value.text == "Small office")
    );
}

#[test]
fn save_restores_original_resources_read_by_range_from_its_source_and_preview_matches() {
    let mut source = Document::with_version("1.7");
    let pages = source.new_object_id();
    let page = source.new_object_id();
    let appearance = source.add_object(Stream::new(
        dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![10.into(),20.into(),150.into(),70.into()]},
        b"q 0.5 g 10 20 140 50 re f Q".to_vec(),
    ));
    let root = source.add_object(dictionary! {"Type" => "Annot", "Subtype" => "FreeText", "Rect" => vec![10.into(),20.into(),150.into(),70.into()], "Contents" => Object::string_literal("Original"), "DA" => Object::string_literal("/Helv 18 Tf 0 0 0 rg"), "AP" => dictionary! {"N" => appearance}, "NM" => Object::string_literal("source"), "P" => page});
    source.set_object(
        page,
        dictionary! {"Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(),0.into(),200.into(),100.into()], "Annots" => vec![Object::Reference(root)]},
    );
    source.set_object(
        pages,
        dictionary! {"Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1},
    );
    let catalog = source.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
    source.trailer.set("Root", catalog);
    let mut original = Vec::new();
    source.save_to(&mut original).unwrap();
    let mut current = source.clone();
    current
        .get_dictionary_mut(root)
        .unwrap()
        .set("Contents", Object::string_literal("Edited"));
    let mut current_bytes = Vec::new();
    current.save_to(&mut current_bytes).unwrap();
    let payload = serde_json::to_vec(&serde_json::json!({"modifiedAt":"D:20261016000000Z","mutations":{"textBoxes":[{"pageIndex":0,"stableKey":"source","annotationId":format!("{}R",root.0),"text":"Original","rect":[10,20,150,70],"rotation":0,"fontSize":18,"color":[0,0,0],"originalAppearance":{"sourceAnnotationId":format!("{}R",root.0)}}]}})).unwrap();
    let output = save_mutations(&current_bytes, &payload, Some(&original)).unwrap();
    let saved = Document::load_mem(&output.data).unwrap();
    let dict = saved.get_dictionary(root).unwrap();
    assert_eq!(
        pdf_string_to_text(dict.get(b"Contents").unwrap()).unwrap(),
        "Original"
    );
    let normal = saved
        .resolved(
            saved
                .resolved(dict.get(b"AP").unwrap())
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"N")
                .unwrap(),
        )
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(
        normal.content,
        source
            .get_object(appearance)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
    );
    // Preview the undone object through the retained source, not the edited working PDF.
    let mutation: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    let preview_request = serde_json::json!({
        "page":{"view":[0,0,200,100],"rotation":0,"userUnit":1},
        "textBoxes":[{"textBox":mutation["mutations"]["textBoxes"][0]}]
    });
    let host = MemoryHost::new(vec![original]);
    FileRequestRunner::new(host.clone())
        .execute(FileRequest {
            operation: FileOperation::TextBoxAppearance,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: &serde_json::to_vec(&preview_request).unwrap(),
        })
        .unwrap();
    let preview = Document::load_mem(&host.sink_bytes()).unwrap();
    let preview_page = *preview.get_pages().get(&1).unwrap();
    let annots = get_page_annots(&preview, preview_page).unwrap();
    assert_eq!(annots.len(), 1);
    let annotation = preview.resolved(&annots[0]).unwrap().as_dict().unwrap();
    let appearance = preview
        .resolved(annotation.get(b"AP").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let preview_normal = preview
        .resolved(appearance.get(b"N").unwrap())
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(preview_normal.content, normal.content);
    assert!(save_mutations(&current_bytes, &payload, None).is_err());
}

#[test]
fn extract_pages_reports_and_optionally_omits_document_attachments_and_metadata() {
    let contains = |haystack: &[u8], needle: &[u8]| {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    };
    let read_catalog = |operation: FileOperation, bytes: &[u8]| -> serde_json::Value {
        let host = MemoryHost::new(vec![bytes.to_vec()]);
        let report = FileRequestRunner::new(host)
            .execute(FileRequest {
                operation,
                source_count: 1,
                after_page: 0,
                pages: &[],
                payload: &[],
            })
            .unwrap();
        serde_json::from_slice(&report.data).unwrap()
    };
    let extract = |bytes: &[u8], pages: &[u32], payload: &[u8]| -> Vec<u8> {
        let host = MemoryHost::new(vec![bytes.to_vec()]);
        FileRequestRunner::new(host.clone())
            .execute(FileRequest {
                operation: FileOperation::ExtractPages,
                source_count: 1,
                after_page: 0,
                pages,
                payload,
            })
            .unwrap();
        host.sink_bytes()
    };

    let mut plain = Document::with_version("1.4");
    let pages_id = plain.new_object_id();
    let p1 = plain.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
    });
    let p2 = plain.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
    });
    plain.objects.insert(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => vec![p1.into(), p2.into()], "Count" => 2 }
            .into(),
    );
    let catalog_id = plain.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    plain.trailer.set("Root", catalog_id);
    let mut plain_bytes = Vec::new();
    plain.save_to(&mut plain_bytes).unwrap();

    let plain_json = read_catalog(FileOperation::ReadOpeningCatalog, &plain_bytes);
    assert!(plain_json.get("hasAttachments").is_none());
    assert!(plain_json.get("hasMetadata").is_none());

    let mut doc = Document::load_mem(&plain_bytes).unwrap();
    doc.get_dictionary_mut(catalog_id)
        .unwrap()
        .set("Collection", dictionary! {});
    let mut empty_portfolio = Vec::new();
    doc.save_to(&mut empty_portfolio).unwrap();
    assert!(read_catalog(FileOperation::ReadCatalog, &empty_portfolio)
        .get("hasAttachments")
        .is_none());
    let schema = doc.add_object(dictionary! { "Type" => "CollectionSchema" });
    let collection = doc.add_object(dictionary! { "Type" => "Collection", "Schema" => schema });
    doc.get_dictionary_mut(catalog_id)
        .unwrap()
        .set("Collection", collection);
    let mut portfolio = Vec::new();
    doc.save_to(&mut portfolio).unwrap();
    for op in [
        FileOperation::ReadOpeningCatalog,
        FileOperation::ReadCatalog,
    ] {
        assert_eq!(
            read_catalog(op, &portfolio)["hasAttachments"],
            serde_json::json!(true),
            "{op:?}"
        );
    }
    let params = doc.add_object(dictionary! { "Size" => 28 });
    doc.add_object(Object::string_literal("UNUSED_3578"));
    let embedded_stream = doc.add_object(Stream::new(
        dictionary! { "Type" => "EmbeddedFile", "Params" => params },
        b"SECRET_ATTACHMENT_BYTES_3578".to_vec(),
    ));
    let filespec = doc.add_object(dictionary! {
        "Type" => "Filespec",
        "F" => Object::string_literal("appendix.txt"),
        "EF" => dictionary! { "F" => embedded_stream },
    });
    let embedded_files = doc.add_object(dictionary! {
        "Names" => vec![Object::string_literal("appendix.txt"), filespec.into()],
    });
    let names_dict = doc.add_object(dictionary! {
        "EmbeddedFiles" => embedded_files,
    });
    let xmp_stream = doc.add_object(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        b"<x:xmpmeta>SECRET_XMP_METADATA_3578</x:xmpmeta>".to_vec(),
    ));
    let info_id = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Confidential Report"),
        "Author" => Object::string_literal("Internal Team"),
    });
    let catalog_id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    {
        let catalog = doc.get_dictionary_mut(catalog_id).unwrap();
        catalog.set("Names", names_dict);
        catalog.set("AF", vec![filespec.into()]);
        catalog.set("Metadata", xmp_stream);
    }
    doc.trailer.set("Info", info_id);
    let mut source_bytes = Vec::new();
    doc.save_to(&mut source_bytes).unwrap();
    // Mark an earlier revision, then replace the Info object in an incremental update.
    let old = source_bytes
        .windows(b"Confidential Report".len())
        .position(|w| w == b"Confidential Report")
        .unwrap();
    source_bytes[old..old + 19].copy_from_slice(b"OLD_REVISION_3578__");
    let start = String::from_utf8_lossy(&source_bytes)
        .rsplit("startxref")
        .next()
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let offset = source_bytes.len();
    source_bytes.extend(
        format!(
            "\n{} 0 obj\n<< /Title (Confidential Report) >>\nendobj\n",
            info_id.0
        )
        .as_bytes(),
    );
    let xref = source_bytes.len();
    source_bytes.extend(format!("xref\n{} 1\n{:010} 00000 n \ntrailer\n<< /Size {} /Root {} 0 R /Info {} 0 R /Prev {} >>\nstartxref\n{}\n%%EOF\n",info_id.0,offset+1,doc.max_id+1,catalog_id.0,info_id.0,start,xref).as_bytes());

    for op in [
        FileOperation::ReadOpeningCatalog,
        FileOperation::ReadCatalog,
    ] {
        let json = read_catalog(op, &source_bytes);
        assert_eq!(json["hasAttachments"], serde_json::json!(true), "{op:?}");
        assert_eq!(json["hasMetadata"], serde_json::json!(true), "{op:?}");
    }

    // Default extract (empty payload) keeps both attachments and metadata.
    let kept_bytes = extract(&source_bytes, &[1], &[]);
    let kept = Document::load_mem(&kept_bytes).unwrap();
    assert_eq!(kept.get_pages().len(), 1);
    assert!(kept.catalog().unwrap().has(b"AF"));
    assert!(kept.catalog().unwrap().has(b"Collection"));
    assert!(kept.catalog().unwrap().has(b"Metadata"));
    assert!(kept.trailer.has(b"Info"));
    assert!(contains(&kept_bytes, b"SECRET_ATTACHMENT_BYTES_3578"));
    assert!(contains(&kept_bytes, b"SECRET_XMP_METADATA_3578"));

    // Leaving out attachments drops /Names /EmbeddedFiles, /AF, and embedded streams, keeping metadata.
    let no_attach_bytes = extract(
        &source_bytes,
        &[1],
        br#"{"includeAttachments":false,"includeMetadata":true}"#,
    );
    let no_attach = Document::load_mem(&no_attach_bytes).unwrap();
    assert!(!no_attach.catalog().unwrap().has(b"AF"));
    assert!(!no_attach.catalog().unwrap().has(b"Collection"));
    assert!(!no_attach.catalog().unwrap().has(b"Names"));
    assert!(no_attach.catalog().unwrap().has(b"Metadata"));
    assert!(no_attach.trailer.has(b"Info"));
    assert!(!contains(&no_attach_bytes, b"SECRET_ATTACHMENT_BYTES_3578"));
    assert!(contains(&no_attach_bytes, b"SECRET_XMP_METADATA_3578"));

    // Leaving out metadata drops /Metadata and trailer /Info, keeping attachments.
    let no_meta_bytes = extract(
        &source_bytes,
        &[1],
        br#"{"includeAttachments":true,"includeMetadata":false}"#,
    );
    let no_meta = Document::load_mem(&no_meta_bytes).unwrap();
    assert!(no_meta.catalog().unwrap().has(b"AF"));
    assert!(!no_meta.catalog().unwrap().has(b"Metadata"));
    assert!(!no_meta.trailer.has(b"Info"));
    assert!(contains(&no_meta_bytes, b"SECRET_ATTACHMENT_BYTES_3578"));
    assert!(!contains(&no_meta_bytes, b"SECRET_XMP_METADATA_3578"));

    // Leaving out both strips attachments, XMP metadata, and /Info completely.
    let stripped_bytes = extract(
        &source_bytes,
        &[1],
        br#"{"includeAttachments":false,"includeMetadata":false}"#,
    );
    let stripped = Document::load_mem(&stripped_bytes).unwrap();
    assert_eq!(stripped.get_pages().len(), 1);
    assert!(!stripped.catalog().unwrap().has(b"AF"));
    assert!(!stripped.catalog().unwrap().has(b"Names"));
    assert!(!stripped.catalog().unwrap().has(b"Metadata"));
    assert!(!stripped.trailer.has(b"Info"));
    assert!(!contains(&stripped_bytes, b"SECRET_ATTACHMENT_BYTES_3578"));
    assert!(!contains(&stripped_bytes, b"SECRET_XMP_METADATA_3578"));
    assert!(!contains(&stripped_bytes, b"Confidential Report"));

    // Walk every xref object loaded by the reader, including unpacked object
    // stream members and unreachable objects, and decode each stream.
    fn inspect(bytes: &[u8], files: bool, metadata: bool) {
        fn append(object: &Object, data: &mut Vec<u8>) {
            match object {
                Object::String(s, _) | Object::Name(s) => data.extend(s),
                Object::Array(a) => a.iter().for_each(|v| append(v, data)),
                Object::Dictionary(d) => d.iter().for_each(|(_, v)| append(v, data)),
                Object::Stream(s) => {
                    s.dict.iter().for_each(|(_, v)| append(v, data));
                    if s.dict.has(b"Filter") {
                        data.extend(s.decompressed_content().unwrap());
                    } else {
                        data.extend(&s.content);
                    }
                }
                _ => {}
            }
        }
        let doc = Document::load_mem(bytes).unwrap();
        assert!(!doc.is_encrypted());
        let mut decoded = Vec::new();
        for object in doc.objects.values() {
            append(object, &mut decoded);
        }
        for (marker, expected) in [
            ("SECRET_ATTACHMENT_BYTES_3578", files),
            ("SECRET_XMP_METADATA_3578", metadata),
            ("Confidential Report", metadata),
            ("OLD_REVISION_3578", false),
            ("UNUSED_3578", false),
        ] {
            assert_eq!(
                decoded
                    .windows(marker.len())
                    .any(|w| w == marker.as_bytes()),
                expected,
                "{marker}"
            );
            if !expected {
                assert!(
                    !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
                    "{marker}"
                );
            }
        }
    }
    inspect(&kept_bytes, true, true);
    inspect(&no_attach_bytes, false, true);
    inspect(&no_meta_bytes, true, false);
    inspect(&stripped_bytes, false, false);

    let mut compressed = doc.clone();
    compressed
        .get_object_mut(embedded_stream)
        .unwrap()
        .as_stream_mut()
        .unwrap()
        .content = b"SECRET_ATTACHMENT_BYTES_3578".repeat(200);
    compressed.compress();
    assert!(compressed
        .get_object(embedded_stream)
        .unwrap()
        .as_stream()
        .unwrap()
        .dict
        .has(b"Filter"));
    compressed.trailer.set(
        "ID",
        vec![
            Object::string_literal("0123456789abcdef"),
            Object::string_literal("abcdef0123456789"),
        ],
    );
    let host = MemoryHost::new(vec![encrypt_document(compressed, "example")]);
    FileRequestRunner::new(host.clone())
        .execute(FileRequest {
            operation: FileOperation::DecryptFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: b"example",
        })
        .unwrap();
    let unlocked = host.sink_bytes();
    inspect(&extract(&unlocked, &[1], b""), true, true);
    inspect(
        &extract(
            &unlocked,
            &[1],
            br#"{"includeAttachments":false,"includeMetadata":false}"#,
        ),
        false,
        false,
    );

    for (key, value, payload) in [
        (
            "AF",
            Object::Array(vec![Object::Reference(filespec)]),
            br#"{"includeAttachments":false}"#.as_slice(),
        ),
        (
            "Metadata",
            Object::Reference(xmp_stream),
            br#"{"includeMetadata":false}"#.as_slice(),
        ),
        (
            "Annots",
            Object::Array(vec![Object::Dictionary(
                dictionary! {"Subtype"=>"FileAttachment","FS"=>filespec},
            )]),
            br#"{"includeAttachments":false,"includeMetadata":false}"#.as_slice(),
        ),
        (
            "SharedSchema",
            Object::Reference(schema),
            br#"{"includeAttachments":false}"#.as_slice(),
        ),
        (
            "SharedParams",
            Object::Reference(params),
            br#"{"includeAttachments":false}"#.as_slice(),
        ),
        (
            "Private",
            Object::Reference(embedded_stream),
            br#"{"includeAttachments":false}"#.as_slice(),
        ),
    ] {
        let mut shared = doc.clone();
        shared.get_dictionary_mut(p1).unwrap().set(key, value);
        let mut bytes = Vec::new();
        shared.save_to(&mut bytes).unwrap();
        let host = MemoryHost::new(vec![bytes.clone()]);
        let result = FileRequestRunner::new(host.clone()).execute(FileRequest {
            operation: FileOperation::ExtractPages,
            source_count: 1,
            after_page: 0,
            pages: &[1],
            payload,
        });
        let error = result.expect_err("must refuse a shared object");
        assert!(
            error.to_string().contains("Cannot omit shared PDF data"),
            "{key}: {error}"
        );
        assert!(host.sink_bytes().is_empty());
        assert!(!extract(&bytes, &[2], payload).is_empty());
    }
}

fn push_pdf_obj(out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]) -> u32 {
    use std::io::Write as _;
    let id = offsets.len() as u32;
    offsets.push(out.len());
    let _ = writeln!(out, "{id} 0 obj");
    out.extend_from_slice(body);
    out.extend_from_slice(b"\nendobj\n");
    id
}

fn synthetic_open_pdf_bytes(page_count: usize) -> Vec<u8> {
    use std::io::Write as _;
    let mut out = Vec::with_capacity(page_count * 192 + 4096);
    out.extend_from_slice(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n");
    let mut offsets: Vec<usize> = vec![0];
    let catalog_id = 1u32;
    let root_pages_id = 2u32;
    offsets.push(0);
    offsets.push(0);
    let stream = b"q 0.15 0.25 0.55 rg 36 700 540 48 re f Q";
    let content_id = push_pdf_obj(
        &mut out,
        &mut offsets,
        format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            stream.len(),
            std::str::from_utf8(stream).unwrap()
        )
        .as_bytes(),
    );
    let resources_id = push_pdf_obj(&mut out, &mut offsets, b"<< >>");
    let mut page_ids = Vec::with_capacity(page_count);
    let mut top_kids = Vec::new();
    let fanout = 16usize;
    if page_count <= fanout {
        for _ in 0..page_count {
            let id = push_pdf_obj(
                &mut out,
                &mut offsets,
                format!(
                    "<< /Type /Page /Parent {root_pages_id} 0 R /MediaBox [0 0 612 792] /CropBox [0 0 612 792] /Resources {resources_id} 0 R /Contents {content_id} 0 R >>"
                )
                .as_bytes(),
            );
            page_ids.push(id);
            top_kids.push(id);
        }
    } else {
        let mut remaining = page_count;
        while remaining > 0 {
            let batch = remaining.min(fanout);
            remaining -= batch;
            let branch_id = offsets.len() as u32;
            offsets.push(0);
            let mut kids = Vec::with_capacity(batch);
            for _ in 0..batch {
                let id = push_pdf_obj(
                    &mut out,
                    &mut offsets,
                    format!(
                        "<< /Type /Page /Parent {branch_id} 0 R /MediaBox [0 0 612 792] /CropBox [0 0 612 792] /Resources {resources_id} 0 R /Contents {content_id} 0 R >>"
                    )
                    .as_bytes(),
                );
                page_ids.push(id);
                kids.push(id);
            }
            let kids_ref = kids
                .iter()
                .map(|id| format!("{id} 0 R"))
                .collect::<Vec<_>>()
                .join(" ");
            offsets[branch_id as usize] = out.len();
            let _ = write!(
                &mut out,
                "{branch_id} 0 obj\n<< /Type /Pages /Parent {root_pages_id} 0 R /Count {batch} /Kids [{kids_ref}] >>\nendobj\n"
            );
            top_kids.push(branch_id);
        }
    }
    let top_kids_ref = top_kids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    offsets[root_pages_id as usize] = out.len();
    let _ = write!(
        &mut out,
        "{root_pages_id} 0 obj\n<< /Type /Pages /Count {page_count} /Kids [{top_kids_ref}] >>\nendobj\n"
    );
    let labels_id = if page_count > 1 {
        push_pdf_obj(
            &mut out,
            &mut offsets,
            b"<< /Nums [0 << /S /r >> 1 << /S /D /St 1 >>] >>",
        )
    } else {
        push_pdf_obj(&mut out, &mut offsets, b"<< /Nums [0 << /S /D /St 1 >>] >>")
    };
    let first_page_id = page_ids[0];
    offsets[catalog_id as usize] = out.len();
    let _ = write!(
        &mut out,
        "{catalog_id} 0 obj\n<< /Type /Catalog /Pages {root_pages_id} 0 R /PageLabels {labels_id} 0 R /OpenAction [{first_page_id} 0 R /Fit] >>\nendobj\n"
    );
    let xref_offset = out.len();
    let total = offsets.len();
    let _ = write!(&mut out, "xref\n0 {total}\n0000000000 65535 f \n");
    for &offset in &offsets[1..] {
        let _ = writeln!(&mut out, "{offset:010} 00000 n ");
    }
    let _ = write!(
        &mut out,
        "trailer\n<< /Size {total} /Root {catalog_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
    );
    out
}

#[test]
fn open_bench_measures_source_bytes_read_for_metadata() {
    for pages in [1usize, 200, 2_000] {
        let bytes = synthetic_open_pdf_bytes(pages);
        let geo_host = MemoryHost::new(vec![bytes.clone()]);
        let geo = FileRequestRunner::new(geo_host.clone())
            .execute(FileRequest {
                operation: FileOperation::ReadPageSizes,
                source_count: 1,
                after_page: 0,
                pages: &[],
                payload: b"",
            })
            .unwrap();
        let geo_json: serde_json::Value = serde_json::from_slice(&geo.data).unwrap();
        assert_eq!(geo_json["pageCount"].as_u64(), Some(pages as u64));

        let cat_host = MemoryHost::new(vec![bytes.clone()]);
        let cat = FileRequestRunner::new(cat_host.clone())
            .execute(FileRequest {
                operation: FileOperation::ReadOpeningCatalog,
                source_count: 1,
                after_page: 0,
                pages: &[],
                payload: b"",
            })
            .unwrap();
        let cat_json: serde_json::Value = serde_json::from_slice(&cat.data).unwrap();
        assert_eq!(cat_json["openingPageIndex"].as_u64(), Some(0));

        let meta_host = MemoryHost::new(vec![bytes.clone()]);
        let meta = FileRequestRunner::new(meta_host.clone())
            .execute(FileRequest {
                operation: FileOperation::ReadOpeningMetadata,
                source_count: 1,
                after_page: 0,
                pages: &[],
                payload: b"",
            })
            .unwrap();
        let meta_json: serde_json::Value = serde_json::from_slice(&meta.data).unwrap();
        assert_eq!(meta_json["pageCount"], geo_json["pageCount"]);
        assert_eq!(meta_json["pages"], geo_json["pages"]);
        assert_eq!(meta_json["catalog"], cat_json);

        let geo_bytes = geo_host.source_bytes_read();
        let cat_bytes = cat_host.source_bytes_read();
        let meta_bytes = meta_host.source_bytes_read();
        assert!(meta_bytes > 0);
        if pages >= 200 {
            assert!(
                meta_bytes < geo_bytes,
                "pages={pages}: combined metadata read {meta_bytes} B must be far smaller than uncached geo read {geo_bytes} B"
            );
        }
        eprintln!(
            "NATIVE_OPEN_BYTES|pages={pages}|file_bytes={}|geo_bytes={geo_bytes}|cat_bytes={cat_bytes}|old_total_bytes={}|meta_bytes={meta_bytes}",
            bytes.len(),
            geo_bytes + cat_bytes
        );
    }
}

#[test]
fn read_opening_metadata_matches_separate_reads_across_edge_cases() {
    let run = |op: FileOperation, bytes: &[u8]| {
        FileRequestRunner::new(MemoryHost::new(vec![bytes.to_vec()])).execute(FileRequest {
            operation: op,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: b"",
        })
    };

    // 1. Named destination in /OpenAction + /PageLabels + /Outlines + metadata/attachments.
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let p1 = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Rotate" => 90,
    });
    let p2 = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 500.into(), 700.into()],
        "UserUnit" => 2.0,
    });
    doc.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![p1.into(), p2.into()],
            "Count" => 2,
        }
        .into(),
    );
    let dests_id = doc.add_object(dictionary! {
        "Names" => vec![
            Object::string_literal("chapter2"),
            Object::Array(vec![p2.into(), Object::Name(b"Fit".to_vec())]),
        ],
    });
    let names_id = doc.add_object(dictionary! { "Dests" => dests_id });
    let labels_id = doc.add_object(dictionary! {
        "Nums" => vec![
            0.into(),
            dictionary! { "S" => "r" }.into(),
            1.into(),
            dictionary! { "S" => "D", "St" => 1 }.into(),
        ],
    });
    let info_id = doc.add_object(dictionary! { "Title" => Object::string_literal("Demo") });
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Names" => names_id,
        "PageLabels" => labels_id,
        "OpenAction" => dictionary! { "S" => "GoTo", "D" => Object::string_literal("chapter2") },
    });
    doc.trailer.set("Root", catalog_id);
    doc.trailer.set("Info", info_id);
    let mut normal = Vec::new();
    doc.save_to(&mut normal).unwrap();

    let geo: serde_json::Value =
        serde_json::from_slice(&run(FileOperation::ReadPageSizes, &normal).unwrap().data).unwrap();
    let cat: serde_json::Value = serde_json::from_slice(
        &run(FileOperation::ReadOpeningCatalog, &normal)
            .unwrap()
            .data,
    )
    .unwrap();
    let meta: serde_json::Value = serde_json::from_slice(
        &run(FileOperation::ReadOpeningMetadata, &normal)
            .unwrap()
            .data,
    )
    .unwrap();
    assert_eq!(meta["pageCount"], geo["pageCount"]);
    assert_eq!(meta["pages"], geo["pages"]);
    assert_eq!(meta["catalog"], cat);
    assert_eq!(meta["catalog"]["openingPageIndex"], serde_json::json!(1));
    assert_eq!(meta["catalog"]["hasMetadata"], serde_json::json!(true));

    // 2. Encrypted PDF fails with the same Encrypted code as ReadPageSizes.
    let mut enc = Document::load_mem(&normal).unwrap();
    let enc_dict = enc.add_object(dictionary! { "Filter" => "Standard", "V" => 2, "R" => 3 });
    enc.trailer.set("Encrypt", enc_dict);
    let mut enc_bytes = Vec::new();
    enc.save_to(&mut enc_bytes).unwrap();
    let geo_err = run(FileOperation::ReadPageSizes, &enc_bytes)
        .unwrap_err()
        .downcast::<crate::NativeError>()
        .unwrap();
    let meta_err = run(FileOperation::ReadOpeningMetadata, &enc_bytes)
        .unwrap_err()
        .downcast::<crate::NativeError>()
        .unwrap();
    assert_eq!(meta_err.code, NativeErrorCode::Encrypted);
    assert_eq!(meta_err.code, geo_err.code);

    // 3. Damaged page tree fails with the same CorruptXref code as ReadPageSizes.
    let mut damaged = Document::load_mem(&normal).unwrap();
    damaged
        .get_dictionary_mut(pages_id)
        .unwrap()
        .set("Count", 99);
    let mut damaged_bytes = Vec::new();
    damaged.save_to(&mut damaged_bytes).unwrap();
    let geo_err = run(FileOperation::ReadPageSizes, &damaged_bytes)
        .unwrap_err()
        .downcast::<crate::NativeError>()
        .unwrap();
    let meta_err = run(FileOperation::ReadOpeningMetadata, &damaged_bytes)
        .unwrap_err()
        .downcast::<crate::NativeError>()
        .unwrap();
    assert_eq!(meta_err.code, NativeErrorCode::CorruptXref);
    assert_eq!(meta_err.code, geo_err.code);

    // 4. Linearized-style incremental PDF with /Prev xref chain returns identical metadata.
    let start = String::from_utf8_lossy(&normal)
        .rsplit("startxref")
        .next()
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let mut incremental = normal.clone();
    let info_offset = incremental.len();
    incremental
        .extend(format!("\n{} 0 obj\n<< /Title (Updated) >>\nendobj\n", info_id.0).as_bytes());
    let xref_offset = incremental.len();
    incremental.extend(
        format!(
            "xref\n{} 1\n{:010} 00000 n \ntrailer\n<< /Size {} /Root {} 0 R /Info {} 0 R /Prev {} >>\nstartxref\n{}\n%%EOF\n",
            info_id.0,
            info_offset + 1,
            doc.max_id + 1,
            catalog_id.0,
            info_id.0,
            start,
            xref_offset,
        )
        .as_bytes(),
    );
    let inc_geo: serde_json::Value = serde_json::from_slice(
        &run(FileOperation::ReadPageSizes, &incremental)
            .unwrap()
            .data,
    )
    .unwrap();
    let inc_cat: serde_json::Value = serde_json::from_slice(
        &run(FileOperation::ReadOpeningCatalog, &incremental)
            .unwrap()
            .data,
    )
    .unwrap();
    let inc_meta: serde_json::Value = serde_json::from_slice(
        &run(FileOperation::ReadOpeningMetadata, &incremental)
            .unwrap()
            .data,
    )
    .unwrap();
    assert_eq!(inc_meta["pageCount"], inc_geo["pageCount"]);
    assert_eq!(inc_meta["pages"], inc_geo["pages"]);
    assert_eq!(inc_meta["catalog"], inc_cat);

    // 5. Lazy /OpenAction page lookup variants match separate reads identically:
    // absent, direct destination array, inline /GoTo array, non-GoTo, integer index, and indirect /OpenAction.
    let indirect_action = {
        let mut variant = Document::load_mem(&normal).unwrap();
        let action_id = variant.add_object(dictionary! {
            "S" => "GoTo",
            "D" => Object::Array(vec![p2.into(), Object::Name(b"Fit".to_vec())]),
        });
        variant
            .get_dictionary_mut(catalog_id)
            .unwrap()
            .set("OpenAction", action_id);
        let mut out = Vec::new();
        variant.save_to(&mut out).unwrap();
        out
    };
    let variants: Vec<(&str, Option<Object>, Option<u64>)> = vec![
        ("absent", None, None),
        (
            "direct-array",
            Some(Object::Array(vec![p2.into(), Object::Name(b"Fit".to_vec())])),
            Some(1),
        ),
        (
            "inline-goto-array",
            Some(
                dictionary! {
                    "S" => "GoTo",
                    "D" => Object::Array(vec![p2.into(), Object::Name(b"Fit".to_vec())]),
                }
                .into(),
            ),
            Some(1),
        ),
        (
            "non-goto",
            Some(dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.invalid") }.into()),
            None,
        ),
        (
            "integer-index",
            Some(Object::Array(vec![1.into(), Object::Name(b"Fit".to_vec())])),
            Some(1),
        ),
    ];
    for (label, open_action, expected_index) in variants {
        let mut variant = Document::load_mem(&normal).unwrap();
        let cat_dict = variant.get_dictionary_mut(catalog_id).unwrap();
        match open_action {
            Some(obj) => cat_dict.set("OpenAction", obj),
            None => {
                let _ = cat_dict.remove(b"OpenAction");
            }
        }
        let mut bytes = Vec::new();
        variant.save_to(&mut bytes).unwrap();
        let cat_only: serde_json::Value =
            serde_json::from_slice(&run(FileOperation::ReadOpeningCatalog, &bytes).unwrap().data)
                .unwrap();
        let combined: serde_json::Value = serde_json::from_slice(
            &run(FileOperation::ReadOpeningMetadata, &bytes)
                .unwrap()
                .data,
        )
        .unwrap();
        assert_eq!(combined["catalog"], cat_only, "variant={label}");
        assert_eq!(
            combined["catalog"]["openingPageIndex"].as_u64(),
            expected_index,
            "variant={label}"
        );
    }
    let ind_cat: serde_json::Value = serde_json::from_slice(
        &run(FileOperation::ReadOpeningCatalog, &indirect_action)
            .unwrap()
            .data,
    )
    .unwrap();
    let ind_meta: serde_json::Value = serde_json::from_slice(
        &run(FileOperation::ReadOpeningMetadata, &indirect_action)
            .unwrap()
            .data,
    )
    .unwrap();
    assert_eq!(ind_meta["catalog"], ind_cat, "variant=indirect-action");
    assert_eq!(
        ind_meta["catalog"]["openingPageIndex"].as_u64(),
        Some(1),
        "variant=indirect-action"
    );
}
