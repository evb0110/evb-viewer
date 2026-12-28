use super::external_tool;
use super::requests::{self, Op, Reply};
use super::sparse_file;

use lopdf::{dictionary, Dictionary, Document, Object, Stream};
use std::{
    env,
    fs::{remove_file, write, File},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn path(label: &str, extension: &str) -> std::path::PathBuf {
    // Tests run in parallel threads and processes and the clock can repeat a value, so
    // the process id and a per-process sequence keep two paths with the same label apart.
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    env::temp_dir().join(format!(
        "evb-pdf-page-ops-{label}-{}-{nonce}-{sequence}.{extension}",
        std::process::id()
    ))
}

fn run_split_pages(input: &Path, output: &Path, instructions: &Path) {
    let result = run_split_pages_output(input, output, instructions);
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
}

fn run_split_pages_output(input: &Path, output: &Path, instructions: &Path) -> Reply {
    requests::run(
        Op::SplitPagesFile,
        &[input],
        Some(output),
        0,
        &[],
        &requests::payload(instructions),
    )
}

fn assert_error_code(output: &Reply, expected_code: &str) -> serde_json::Value {
    assert!(!output.is_ok());
    let envelope: serde_json::Value = serde_json::from_slice(&output.error).unwrap();
    assert_eq!(envelope["code"], expected_code, "{envelope}");
    envelope
}

fn save_single_page_pdf(
    path: &Path,
    contents: Stream,
) -> (Document, lopdf::ObjectId, lopdf::ObjectId) {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let content_id = document.add_object(contents);
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
        "Contents" => content_id,
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(path).unwrap();
    (document, catalog_id, page_id)
}

fn qpdf_path() -> PathBuf {
    external_tool::tool_path("QPDF_PATH", "qpdf", "qpdf")
}

fn write_sparse_pdf_above_encoded_limit(path: &Path) -> u64 {
    const STREAM_BYTES: u64 = 513 * 1024 * 1024;
    let mut file = sparse_file::create_sparse_file(path);
    file.write_all(b"%PDF-1.4\n%\x80\x81\x82\x83\n").unwrap();
    let mut offsets = Vec::new();
    offsets.push(file.stream_position().unwrap());
    file.write_all(b"1 0 obj\n<</Type/Catalog/Pages 2 0 R>>\nendobj\n")
        .unwrap();
    offsets.push(file.stream_position().unwrap());
    file.write_all(b"2 0 obj\n<</Type/Pages/Kids[3 0 R]/Count 1>>\nendobj\n")
        .unwrap();
    offsets.push(file.stream_position().unwrap());
    file.write_all(
        b"3 0 obj\n<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Contents 4 0 R>>\nendobj\n",
    )
    .unwrap();
    offsets.push(file.stream_position().unwrap());
    file.write_all(format!("4 0 obj\n<</Length {STREAM_BYTES}>>\nstream\n").as_bytes())
        .unwrap();
    file.seek(SeekFrom::Current(i64::try_from(STREAM_BYTES).unwrap()))
        .unwrap();
    file.write_all(b"\nendstream\nendobj\n").unwrap();
    let xref_offset = file.stream_position().unwrap();
    file.write_all(b"xref\n0 5\n0000000000 65535 f \n").unwrap();
    for offset in offsets {
        file.write_all(format!("{offset:010} 00000 n \n").as_bytes())
            .unwrap();
    }
    file.write_all(
        format!("trailer\n<</Size 5/Root 1 0 R>>\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
    )
    .unwrap();
    file.sync_all().unwrap();
    file.metadata().unwrap().len()
}

#[test]
fn split_pages_accepts_pdf_input_above_the_shared_encoded_limit() {
    let input = path("oversized-input", "pdf");
    let output = path("oversized-output", "pdf");
    let instructions = path("oversized-instructions", "json");
    let original_len = write_sparse_pdf_above_encoded_limit(&input);
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":100}}]}]}"#,
    )
    .unwrap();

    let result = requests::run(
        Op::SplitPagesFile,
        &[&input],
        Some(&output),
        0,
        &[],
        &requests::payload(&instructions),
    );

    assert!(
        result.is_ok(),
        "split-pages failed: {}",
        String::from_utf8_lossy(&result.error)
    );
    assert!(output.metadata().unwrap().len() > original_len);

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

#[test]
fn split_pages_rejects_deep_optional_content_graph_in_the_real_binary() {
    let input = path("deep-ocg-input", "pdf");
    let output = path("deep-ocg-output", "pdf");
    let instructions = path("deep-ocg-instructions", "json");
    let (mut document, catalog_id, _) =
        save_single_page_pdf(&input, Stream::new(dictionary! {}, Vec::new()));
    let mut nested = Object::Null;
    for _ in 0..66 {
        nested = Object::Array(vec![nested]);
    }
    document
        .get_dictionary_mut(catalog_id)
        .unwrap()
        .set("OCProperties", nested);
    document.save(&input).unwrap();
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120}}]}]}"#,
    )
    .unwrap();

    let result = run_split_pages_output(&input, &output, &instructions);
    let envelope = assert_error_code(&result, "too-large");
    assert!(envelope["message"]
        .as_str()
        .unwrap()
        .contains("64-level traversal ceiling"));

    for path in [input, output, instructions] {
        let _ = remove_file(path);
    }
}

#[test]
fn page_sizes_rejects_compressed_page_content_over_the_decode_limit() {
    let input = path("decompression-input", "pdf");
    let output = path("decompression-output", "json");
    let mut stream = Stream::new(dictionary! {}, vec![b' '; (64 * 1024 * 1024) + 1]);
    stream.compress().unwrap();
    let (mut document, _, page_id) = save_single_page_pdf(&input, stream);
    let image_id = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1,
            "Height" => 1,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        vec![0],
    ));
    document.get_dictionary_mut(page_id).unwrap().set(
        "Resources",
        dictionary! {"XObject" => dictionary! {"Im0" => image_id}},
    );
    document.save(&input).unwrap();

    let result = requests::run(
        Op::ReadPageSizesSidecar,
        &[&input],
        Some(&output),
        0,
        &[],
        b"",
    );
    let envelope = assert_error_code(&result, "too-large");
    assert!(envelope["message"]
        .as_str()
        .unwrap()
        .contains("67108864-byte decompression ceiling"));

    let _ = remove_file(input);
    let _ = remove_file(output);
}

#[test]
fn split_pages_rejects_sparse_sidecar_above_the_shared_byte_limit() {
    let input = path("oversized-sidecar-input", "pdf");
    let output = path("oversized-sidecar-output", "pdf");
    let instructions = path("oversized-sidecar-instructions", "json");
    save_single_page_pdf(&input, Stream::new(dictionary! {}, Vec::new()));
    File::create(&instructions)
        .unwrap()
        .set_len((256 * 1024 * 1024) + 1)
        .unwrap();

    let result = run_split_pages_output(&input, &output, &instructions);
    let envelope = assert_error_code(&result, "too-large");
    assert!(envelope["message"]
        .as_str()
        .unwrap()
        .contains("268435456-byte admission ceiling"));
    assert!(!output.exists());

    for path in [input, output, instructions] {
        let _ = remove_file(path);
    }
}

#[test]
fn split_pages_rejects_source_index_arithmetic_overflow_without_panicking() {
    let input = path("overflow-index-input", "pdf");
    let output = path("overflow-index-output", "pdf");
    let instructions = path("overflow-index-instructions", "json");
    save_single_page_pdf(&input, Stream::new(dictionary! {}, Vec::new()));
    write(
        &instructions,
        format!(
            r#"{{"pages":[{{"sourcePageIndex":{},"rotationQuarterTurns":0,"outputs":[{{"cropRect":{{"x":0,"y":0,"width":200,"height":120}}}}]}}]}}"#,
            usize::MAX
        ),
    )
    .unwrap();

    let result = run_split_pages_output(&input, &output, &instructions);
    let envelope = assert_error_code(&result, "invalid-request");
    assert_eq!(
        envelope["message"],
        "split-pages sourcePageIndex is too large"
    );
    assert!(!String::from_utf8_lossy(&result.error).contains("panic"));

    for path in [input, output, instructions] {
        let _ = remove_file(path);
    }
}

#[test]
fn split_pages_preserves_vector_objects_and_applies_boxes_and_rotation() {
    let input = path("split-input", "pdf");
    let output = path("split-output", "pdf");
    let instructions = path("split-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let font_id = document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let content_bytes = b"BT /F1 18 Tf 24 100 Td (Vector text) Tj ET".to_vec();
    let content_id = document.add_object(Stream::new(dictionary! {}, content_bytes.clone()));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => content_id,
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(&instructions, r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":1,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120}},{"cropRect":{"x":100,"y":0,"width":100,"height":120}}]}]}"#).unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let pages = split.get_pages();
    assert_eq!(pages.len(), 2);
    for (page_number, expected_box) in [(1, vec![0, 0, 100, 120]), (2, vec![100, 0, 200, 120])] {
        let page = split
            .get_dictionary(*pages.get(&page_number).unwrap())
            .unwrap();
        for key in [b"MediaBox".as_slice(), b"CropBox".as_slice()] {
            let values = page.get(key).unwrap().as_array().unwrap();
            assert_eq!(
                values
                    .iter()
                    .map(|value| value.as_i64().unwrap())
                    .collect::<Vec<_>>(),
                expected_box
            );
        }
        assert_eq!(page.get(b"Rotate").unwrap().as_i64().unwrap(), 90);
        let content = page.get(b"Contents").unwrap().as_reference().unwrap();
        assert_eq!(
            split
                .get_object(content)
                .unwrap()
                .as_stream()
                .unwrap()
                .content,
            content_bytes
        );
        let resources = page.get(b"Resources").unwrap().as_dict().unwrap();
        let fonts = resources.get(b"Font").unwrap().as_dict().unwrap();
        let preserved_font = fonts.get(b"F1").unwrap().as_reference().unwrap();
        assert_eq!(
            format!("{:?}", split.get_object(preserved_font).unwrap()),
            format!("{:?}", document.get_object(font_id).unwrap()),
        );
    }

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

#[test]
fn split_pages_small_rewrite_is_safe_for_same_path_and_hardlink_output() {
    for hardlink_output in [false, true] {
        let label = if hardlink_output {
            "split-alias-hardlink"
        } else {
            "split-alias-same-path"
        };
        let input = path(&format!("{label}-input"), "pdf");
        let output = path(&format!("{label}-output"), "pdf");
        let instructions = path(&format!("{label}-instructions"), "json");
        save_single_page_pdf(&input, Stream::new(dictionary! {}, Vec::new()));
        let original_input = std::fs::read(&input).unwrap();
        let destination = if hardlink_output {
            std::fs::hard_link(&input, &output).unwrap();
            output.clone()
        } else {
            input.clone()
        };
        write(
            &instructions,
            r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120}}]}]}"#,
        )
        .unwrap();

        run_split_pages(&input, &destination, &instructions);

        let split = Document::load(&destination).unwrap();
        assert_eq!(split.get_pages().len(), 1);
        if hardlink_output {
            assert_eq!(std::fs::read(&input).unwrap(), original_input);
            assert!(Document::load(&input).is_ok());
        }

        for file in [input, output, instructions] {
            let _ = remove_file(file);
        }
    }
}

#[test]
fn split_pages_preserves_valid_optional_content_properties() {
    let input = path("split-ocg-input", "pdf");
    let output = path("split-ocg-output", "pdf");
    let instructions = path("split-ocg-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
        "Contents" => content_id,
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let group_id = document.add_object(dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal("Visible layer"),
    });
    let properties_id = document.add_object(dictionary! {
        "OCGs" => vec![Object::Reference(group_id)],
        "D" => dictionary! {
            "Name" => Object::string_literal("Default"),
            "Order" => vec![Object::Reference(group_id)],
            "ON" => vec![Object::Reference(group_id)],
        },
    });
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "OCProperties" => properties_id,
    });
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(&instructions, r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120}}]}]}"#).unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let split_catalog_id = split.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let split_catalog = split.get_dictionary(split_catalog_id).unwrap();
    let properties = match split_catalog.get(b"OCProperties").unwrap() {
        Object::Reference(id) => split.get_dictionary(*id).unwrap(),
        Object::Dictionary(dictionary) => dictionary,
        value => panic!("OCProperties must be a dictionary, got {value:?}"),
    };
    let groups = match properties.get(b"OCGs").unwrap() {
        Object::Array(groups) => groups,
        Object::Reference(id) => split.get_object(*id).unwrap().as_array().unwrap(),
        value => panic!("OCGs must be an array, got {value:?}"),
    };
    assert_eq!(groups.len(), 1);
    let group_id = groups[0].as_reference().unwrap();
    let group = split.get_dictionary(group_id).unwrap();
    assert_eq!(group.get(b"Type").unwrap().as_name().unwrap(), b"OCG");

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

#[test]
fn split_pages_drops_incomplete_optional_content_properties() {
    let input = path("split-incomplete-ocg-input", "pdf");
    let output = path("split-incomplete-ocg-output", "pdf");
    let instructions = path("split-incomplete-ocg-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
        "Contents" => content_id,
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "OCProperties" => dictionary! {
            "D" => dictionary! { "Order" => Vec::<Object>::new() },
        },
    });
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(&instructions, r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120}}]}]}"#).unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let split_catalog_id = split.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let split_catalog = split.get_dictionary(split_catalog_id).unwrap();
    assert!(split_catalog.get(b"OCProperties").is_err());

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

#[test]
fn split_pages_prunes_objects_reachable_only_from_unselected_source_pages() {
    let input = path("split-prune-input", "pdf");
    let output = path("split-prune-output", "pdf");
    let instructions = path("split-prune-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let kept_content = b"BT (Kept page) Tj ET".to_vec();
    let unselected_content = b"BT (Unselected page) Tj ET".to_vec();
    let kept_content_id = document.add_object(Stream::new(dictionary! {}, kept_content.clone()));
    let unselected_content_id =
        document.add_object(Stream::new(dictionary! {}, unselected_content.clone()));
    let kept_page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
        "Contents" => kept_content_id,
    });
    let unselected_page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
        "Contents" => unselected_content_id,
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(kept_page_id), Object::Reference(unselected_page_id)],
            "Count" => 2,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(&instructions, r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120}}]}]}"#).unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    assert_eq!(split.get_pages().len(), 1);
    let contents = split
        .objects
        .values()
        .filter_map(|object| object.as_stream().ok())
        .map(|stream| stream.content.clone())
        .collect::<Vec<_>>();
    assert!(contents.contains(&kept_content));
    assert!(
        !contents.contains(&unselected_content),
        "the unselected source page's content stream survived pruning"
    );

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

#[test]
fn split_pages_prunes_optional_content_objects_orphaned_by_the_dropped_catalog_entry() {
    let input = path("split-orphan-ocg-input", "pdf");
    let output = path("split-orphan-ocg-output", "pdf");
    let instructions = path("split-orphan-ocg-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
        "Contents" => content_id,
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let group_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Name" => Object::string_literal("Orphaned layer"),
    });
    let properties_id = document.add_object(dictionary! {
        "OCGs" => vec![Object::Reference(group_id)],
        "D" => dictionary! {},
    });
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "OCProperties" => properties_id,
    });
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(&instructions, r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120}}]}]}"#).unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let split_catalog_id = split.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let split_catalog = split.get_dictionary(split_catalog_id).unwrap();
    assert!(split_catalog.get(b"OCProperties").is_err());
    let dictionaries = split
        .objects
        .values()
        .filter_map(|object| object.as_dict().ok())
        .collect::<Vec<_>>();
    assert!(
        !dictionaries
            .iter()
            .any(|dictionary| dictionary.get(b"OCGs").is_ok()),
        "the optional-content properties dictionary survived pruning"
    );
    assert!(
        !dictionaries.iter().any(|dictionary| dictionary
            .get(b"Name")
            .and_then(Object::as_str)
            .is_ok_and(|name| name == b"Orphaned layer")),
        "the optional-content group survived pruning"
    );

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

/// Matching page size on the lossless path means a physically smaller page has
/// to become the document's rectangle. The content transform carries the
/// page's own objects there: the original content stream, font and annotation
/// survive untouched, and only the placement changes.
#[test]
fn split_pages_scales_content_and_annotations_onto_the_canvas() {
    let input = path("split-scale-input", "pdf");
    let output = path("split-scale-output", "pdf");
    let instructions = path("split-scale-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let font_id = document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let content_bytes = b"BT /F1 9 Tf 10 20 Td (Half size) Tj ET".to_vec();
    let content_id = document.add_object(Stream::new(dictionary! {}, content_bytes.clone()));
    // An appearance must paint in the same place as the scaled page content.
    let appearance_bytes = b"0 0 1 rg 0 0 20 20 re f".to_vec();
    let appearance_id = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
        },
        appearance_bytes.clone(),
    ));
    let annotation_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Square",
        "Rect" => vec![10.into(), 20.into(), 30.into(), 40.into()],
        "AP" => dictionary! { "N" => Object::Reference(appearance_id) },
    });
    // The annotations the app writes with no appearance stream at all: a reader
    // draws them from these coordinate arrays, so an array left behind puts the
    // drawing somewhere its own rectangle no longer is.
    let ink_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Ink",
        "Rect" => vec![5.into(), 5.into(), 45.into(), 25.into()],
        "InkList" => vec![
            Object::Array(vec![5.into(), 5.into(), 15.into(), 25.into()]),
            Object::Array(vec![25.into(), 10.into(), 45.into(), 20.into()]),
        ],
    });
    let line_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Line",
        "Rect" => vec![1.into(), 2.into(), 31.into(), 42.into()],
        "L" => vec![1.into(), 2.into(), 31.into(), 42.into()],
        "CL" => vec![1.into(), 2.into(), 11.into(), 12.into(), 21.into(), 22.into()],
    });
    let polygon_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Polygon",
        "Rect" => vec![0.into(), 0.into(), 30.into(), 30.into()],
        "Vertices" => vec![0.into(), 0.into(), 30.into(), 0.into(), 15.into(), 30.into()],
    });
    // A malformed array — an odd number of coordinates — is left exactly as it
    // is rather than half-transformed into a shape no reader accepts.
    let malformed_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Polygon",
        "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
        "Vertices" => vec![1.into(), 2.into(), 3.into()],
    });
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 60.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Annots" => vec![
            Object::Reference(annotation_id),
            Object::Reference(ink_id),
            Object::Reference(line_id),
            Object::Reference(polygon_id),
            Object::Reference(malformed_id),
        ],
        "Contents" => content_id,
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120},"contentTransform":{"scale":2,"translateX":0,"translateY":0}}]}]}"#,
    )
    .unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let pages = split.get_pages();
    assert_eq!(pages.len(), 1);
    let page = split.get_dictionary(*pages.get(&1).unwrap()).unwrap();
    for key in [b"MediaBox".as_slice(), b"CropBox".as_slice()] {
        assert_eq!(
            page.get(key)
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_i64().unwrap())
                .collect::<Vec<_>>(),
            vec![0, 0, 200, 120]
        );
    }

    // The page's content is the source stream, unchanged, between a transform
    // and its restore: nothing was rewritten or resampled.
    let streams = page
        .get(b"Contents")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|value| {
            split
                .get_object(value.as_reference().unwrap())
                .unwrap()
                .as_stream()
                .unwrap()
                .content
                .clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(streams.len(), 3);
    assert_eq!(String::from_utf8_lossy(&streams[0]), "q 2 0 0 2 0 0 cm\n");
    assert_eq!(streams[1], content_bytes);
    assert_eq!(String::from_utf8_lossy(&streams[2]), "\nQ\n");

    // Every annotation moved with the content it marks — the rectangle an
    // appearance stream is mapped into, and the coordinate arrays a reader
    // draws an appearance-less annotation from.
    let annotations = page
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|value| {
            split
                .get_object(value.as_reference().unwrap())
                .unwrap()
                .as_dict()
                .unwrap()
        })
        .collect::<Vec<_>>();
    let numbers = |dictionary: &Dictionary, key: &[u8]| {
        dictionary
            .get(key)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(numbers(annotations[0], b"Rect"), vec![20, 40, 60, 80]);
    // Isolate the appearance from the later ink and line annotations that
    // deliberately overlap its blue pixels.
    let appearance_pdf = path("split-appearance-only", "pdf");
    let mut appearance_document = Document::load(&output).unwrap();
    let appearance_page = appearance_document.get_pages()[&1];
    let square = appearance_document
        .get_dictionary(appearance_page)
        .unwrap()
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap()[0]
        .clone();
    appearance_document
        .get_dictionary_mut(appearance_page)
        .unwrap()
        .set("Annots", vec![square]);
    appearance_document.save(&appearance_pdf).unwrap();
    let rendered = Command::new(external_tool::tool_path(
        "PDFTOPPM_PATH",
        "poppler",
        "pdftoppm",
    ))
    .args(["-r", "72", "-singlefile"])
    .arg(&appearance_pdf)
    .output()
    .unwrap();
    assert!(rendered.status.success());
    let mut header = rendered.stdout.splitn(4, |byte| *byte == b'\n');
    assert_eq!(header.next().unwrap(), b"P6");
    assert_eq!(header.next().unwrap(), b"200 120");
    assert_eq!(header.next().unwrap(), b"255");
    let blue = header
        .next()
        .unwrap()
        .chunks_exact(3)
        .enumerate()
        .filter(|(_, rgb)| rgb[0] < 30 && rgb[1] < 30 && rgb[2] > 200)
        .map(|(index, _)| (index % 200, index / 200))
        .collect::<Vec<_>>();
    assert_eq!(blue.len(), 1600);
    assert_eq!(
        blue.iter().map(|point| point.0).sum::<usize>(),
        1600 * 79 / 2
    );
    assert_eq!(
        blue.iter().map(|point| point.1).sum::<usize>(),
        1600 * 119 / 2
    );

    assert_eq!(numbers(annotations[1], b"Rect"), vec![10, 10, 90, 50]);
    let ink = annotations[1]
        .get(b"InkList")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|stroke| {
            stroke
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_i64().unwrap())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(ink, vec![vec![10, 10, 30, 50], vec![50, 20, 90, 40]]);

    assert_eq!(numbers(annotations[2], b"L"), vec![2, 4, 62, 84]);
    assert_eq!(numbers(annotations[2], b"CL"), vec![2, 4, 22, 24, 42, 44]);
    assert_eq!(
        numbers(annotations[3], b"Vertices"),
        vec![0, 0, 60, 0, 30, 60]
    );
    // The malformed array is the one thing that did not move: its own rectangle
    // did, but a shape this tool cannot read is left intact rather than
    // rewritten into one no reader accepts.
    assert_eq!(numbers(annotations[4], b"Vertices"), vec![1, 2, 3]);
    assert_eq!(numbers(annotations[4], b"Rect"), vec![0, 0, 20, 20]);

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
    let _ = remove_file(appearance_pdf);
}

/// qpdf — which is what writes the working copies this pipeline splits — stores
/// a page's content list and its annotation list as indirect objects, both of
/// which PDF allows anywhere the direct form is allowed. A transform that reads
/// only the direct form puts an array where a reader expects a content stream,
/// which renders as a blank page, and leaves every annotation coordinate at the
/// scale the content no longer has.
#[test]
fn split_pages_scales_content_and_annotations_reached_through_indirect_objects() {
    let input = path("split-indirect-input", "pdf");
    let output = path("split-indirect-output", "pdf");
    let instructions = path("split-indirect-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let font_id = document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    // Two content streams, listed through one indirect array — the shape qpdf
    // writes whenever a page's content arrived in more than one piece.
    let first_content = b"BT /F1 9 Tf 10 20 Td (First stream) Tj ET\n".to_vec();
    let second_content = b"BT /F1 9 Tf 10 40 Td (Second stream) Tj ET\n".to_vec();
    let first_content_id = document.add_object(Stream::new(dictionary! {}, first_content.clone()));
    let second_content_id =
        document.add_object(Stream::new(dictionary! {}, second_content.clone()));
    let contents_id = document.add_object(Object::Array(vec![
        Object::Reference(first_content_id),
        Object::Reference(second_content_id),
    ]));
    let highlight_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Highlight",
        "Rect" => vec![10.into(), 20.into(), 30.into(), 40.into()],
        "QuadPoints" => vec![
            10.into(), 40.into(), 30.into(), 40.into(),
            10.into(), 20.into(), 30.into(), 20.into(),
        ],
    });
    let ink_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Ink",
        "Rect" => vec![5.into(), 5.into(), 45.into(), 25.into()],
        "InkList" => vec![
            Object::Array(vec![5.into(), 5.into(), 15.into(), 25.into()]),
            Object::Array(vec![25.into(), 10.into(), 45.into(), 20.into()]),
        ],
    });
    let line_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Line",
        "Rect" => vec![1.into(), 2.into(), 31.into(), 42.into()],
        "L" => vec![1.into(), 2.into(), 31.into(), 42.into()],
        "CL" => vec![1.into(), 2.into(), 11.into(), 12.into(), 21.into(), 22.into()],
    });
    let polygon_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Polygon",
        "Rect" => vec![0.into(), 0.into(), 30.into(), 30.into()],
        "Vertices" => vec![0.into(), 0.into(), 30.into(), 0.into(), 15.into(), 30.into()],
    });
    // Malformed even behind the indirection: left intact rather than rewritten
    // into a shape no reader accepts.
    let malformed_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Polygon",
        "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
        "Vertices" => vec![1.into(), 2.into(), 3.into()],
    });
    let annots_id = document.add_object(Object::Array(vec![
        Object::Reference(highlight_id),
        Object::Reference(ink_id),
        Object::Reference(line_id),
        Object::Reference(polygon_id),
        Object::Reference(malformed_id),
    ]));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 60.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Annots" => Object::Reference(annots_id),
        "Contents" => Object::Reference(contents_id),
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120},"contentTransform":{"scale":2,"translateX":0,"translateY":0}}]}]}"#,
    )
    .unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let pages = split.get_pages();
    assert_eq!(pages.len(), 1);
    let page = split.get_dictionary(*pages.get(&1).unwrap()).unwrap();

    // Every entry of the page's content is a stream a reader can execute — the
    // transform, both original streams in order, and the restore. An array left
    // among them is what makes pdftoppm report weird page contents and draw an
    // empty page.
    let streams = page
        .get(b"Contents")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|value| {
            split
                .get_object(value.as_reference().unwrap())
                .unwrap()
                .as_stream()
                .unwrap()
                .content
                .clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        streams,
        vec![
            b"q 2 0 0 2 0 0 cm\n".to_vec(),
            first_content,
            second_content,
            b"\nQ\n".to_vec(),
        ]
    );

    let annotations = page
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|value| {
            split
                .get_object(value.as_reference().unwrap())
                .unwrap()
                .as_dict()
                .unwrap()
        })
        .collect::<Vec<_>>();
    let numbers = |dictionary: &Dictionary, key: &[u8]| {
        dictionary
            .get(key)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(numbers(annotations[0], b"Rect"), vec![20, 40, 60, 80]);
    assert_eq!(
        numbers(annotations[0], b"QuadPoints"),
        vec![20, 80, 60, 80, 20, 40, 60, 40]
    );
    assert_eq!(numbers(annotations[1], b"Rect"), vec![10, 10, 90, 50]);
    assert_eq!(
        annotations[1]
            .get(b"InkList")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|stroke| stroke
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_i64().unwrap())
                .collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        vec![vec![10, 10, 30, 50], vec![50, 20, 90, 40]]
    );
    assert_eq!(numbers(annotations[2], b"L"), vec![2, 4, 62, 84]);
    assert_eq!(numbers(annotations[2], b"CL"), vec![2, 4, 22, 24, 42, 44]);
    assert_eq!(
        numbers(annotations[3], b"Vertices"),
        vec![0, 0, 60, 0, 30, 60]
    );
    assert_eq!(numbers(annotations[4], b"Vertices"), vec![1, 2, 3]);
    assert_eq!(numbers(annotations[4], b"Rect"), vec![0, 0, 20, 20]);

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

/// The annotation list on its own, behind an indirect object while the content
/// is direct: the coordinates still have to follow the content, so this holds
/// even when nothing about the content list is unusual.
#[test]
fn split_pages_scales_annotations_listed_through_an_indirect_object() {
    let input = path("split-indirect-annots-input", "pdf");
    let output = path("split-indirect-annots-output", "pdf");
    let instructions = path("split-indirect-annots-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let content_id = document.add_object(Stream::new(
        dictionary! {},
        b"BT (Content) Tj ET\n".to_vec(),
    ));
    let square_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Square",
        "Rect" => vec![10.into(), 20.into(), 30.into(), 40.into()],
    });
    let annots_id = document.add_object(Object::Array(vec![Object::Reference(square_id)]));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 60.into()],
        "Annots" => Object::Reference(annots_id),
        "Contents" => content_id,
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120},"contentTransform":{"scale":2,"translateX":0,"translateY":0}}]}]}"#,
    )
    .unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let page = split
        .get_dictionary(*split.get_pages().get(&1).unwrap())
        .unwrap();
    let annotation = split
        .dereference(page.get(b"Annots").unwrap())
        .unwrap()
        .1
        .as_array()
        .unwrap()
        .first()
        .and_then(|value| split.dereference(value).ok())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert_eq!(
        annotation
            .get(b"Rect")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_i64().unwrap())
            .collect::<Vec<_>>(),
        vec![20, 40, 60, 80]
    );

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

/// The same page, split without a content transform at all: the indirect
/// content list still has to arrive as a list of streams rather than as one
/// reference to an array that a reader cannot execute.
#[test]
fn split_pages_keeps_an_indirect_content_array_executable_without_a_transform() {
    let input = path("split-indirect-plain-input", "pdf");
    let output = path("split-indirect-plain-output", "pdf");
    let instructions = path("split-indirect-plain-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let first_content = b"BT (First) Tj ET\n".to_vec();
    let second_content = b"BT (Second) Tj ET\n".to_vec();
    let first_content_id = document.add_object(Stream::new(dictionary! {}, first_content.clone()));
    let second_content_id =
        document.add_object(Stream::new(dictionary! {}, second_content.clone()));
    let contents_id = document.add_object(Object::Array(vec![
        Object::Reference(first_content_id),
        Object::Reference(second_content_id),
    ]));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
        "Contents" => Object::Reference(contents_id),
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(&instructions, r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120}}]}]}"#).unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let pages = split.get_pages();
    let page = split.get_dictionary(*pages.get(&1).unwrap()).unwrap();
    // Untransformed pages keep the page's own Contents value, so the entry the
    // reader follows still has to resolve to the two source streams.
    let contents = split
        .dereference(page.get(b"Contents").unwrap())
        .unwrap()
        .1
        .as_array()
        .unwrap()
        .iter()
        .map(|value| {
            split
                .dereference(value)
                .unwrap()
                .1
                .as_stream()
                .unwrap()
                .content
                .clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(contents, vec![first_content, second_content]);

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

/// A coordinate array is an object like any other, so a writer may store it
/// indirectly — the whole array, one stroke of an ink drawing, or a single
/// number. Reading only the direct form leaves those coordinates at the scale
/// the content no longer has, which is the note drifting off what it marks.
///
/// And an annotation this tool cannot read at all is carried over untouched:
/// dropping it would delete a note the source page still shows.
#[test]
fn split_pages_scales_annotation_coordinates_stored_as_indirect_objects() {
    let input = path("split-indirect-coords-input", "pdf");
    let output = path("split-indirect-coords-output", "pdf");
    let instructions = path("split-indirect-coords-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let content_id = document.add_object(Stream::new(
        dictionary! {},
        b"BT (Content) Tj ET\n".to_vec(),
    ));
    let rect_id = document.add_object(Object::Array(vec![
        10.into(),
        20.into(),
        30.into(),
        40.into(),
    ]));
    let quad_points_id = document.add_object(Object::Array(vec![
        10.into(),
        40.into(),
        30.into(),
        40.into(),
        10.into(),
        20.into(),
        30.into(),
        20.into(),
    ]));
    let highlight_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Highlight",
        "Rect" => Object::Reference(rect_id),
        "QuadPoints" => Object::Reference(quad_points_id),
    });
    // The list, one of its strokes, and one coordinate of the other: all three
    // levels of indirection PDF allows inside one drawing.
    let first_stroke_id = document.add_object(Object::Array(vec![
        5.into(),
        5.into(),
        15.into(),
        25.into(),
    ]));
    let stroke_y_id = document.add_object(Object::Integer(20));
    let ink_list_id = document.add_object(Object::Array(vec![
        Object::Reference(first_stroke_id),
        Object::Array(vec![
            25.into(),
            10.into(),
            45.into(),
            Object::Reference(stroke_y_id),
        ]),
    ]));
    let ink_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Ink",
        "Rect" => vec![5.into(), 5.into(), 45.into(), 25.into()],
        "InkList" => Object::Reference(ink_list_id),
    });
    // An annotation whose object the source is missing. It cannot be
    // transformed, and it is written out exactly as it arrived.
    let missing_id = (9_999, 0);
    let annots_id = document.add_object(Object::Array(vec![
        Object::Reference(highlight_id),
        Object::Reference(ink_id),
        Object::Reference(missing_id),
    ]));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 60.into()],
        "Annots" => Object::Reference(annots_id),
        "Contents" => content_id,
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120},"contentTransform":{"scale":2,"translateX":0,"translateY":0}}]}]}"#,
    )
    .unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let page = split
        .get_dictionary(*split.get_pages().get(&1).unwrap())
        .unwrap();
    let entries = split
        .dereference(page.get(b"Annots").unwrap())
        .unwrap()
        .1
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(entries.len(), 3);
    let annotation = |index: usize| {
        split
            .dereference(&entries[index])
            .unwrap()
            .1
            .as_dict()
            .unwrap()
    };
    let numbers = |dictionary: &Dictionary, key: &[u8]| {
        split
            .dereference(dictionary.get(key).unwrap())
            .unwrap()
            .1
            .as_array()
            .unwrap()
            .iter()
            .map(|value| split.dereference(value).unwrap().1.as_i64().unwrap())
            .collect::<Vec<_>>()
    };

    assert_eq!(numbers(annotation(0), b"Rect"), vec![20, 40, 60, 80]);
    assert_eq!(
        numbers(annotation(0), b"QuadPoints"),
        vec![20, 80, 60, 80, 20, 40, 60, 40]
    );
    assert_eq!(
        split
            .dereference(annotation(1).get(b"InkList").unwrap())
            .unwrap()
            .1
            .as_array()
            .unwrap()
            .iter()
            .map(|stroke| split
                .dereference(stroke)
                .unwrap()
                .1
                .as_array()
                .unwrap()
                .iter()
                .map(|value| split.dereference(value).unwrap().1.as_i64().unwrap())
                .collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        vec![vec![10, 10, 30, 50], vec![50, 20, 90, 40]]
    );
    // The unreadable one is still on the page, still the reference it was.
    assert!(entries[2].as_reference().is_ok());
    assert!(split.dereference(&entries[2]).is_err());

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

#[test]
fn split_pages_moves_a_note_thread_whole_to_the_half_that_holds_its_root() {
    let input = path("split-thread-input", "pdf");
    let output = path("split-thread-output", "pdf");
    let instructions = path("split-thread-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
    let content_id = document.add_object(Stream::new(
        dictionary! {},
        b"BT (Content) Tj ET\n".to_vec(),
    ));
    let root_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "P" => page_id,
        "Rect" => vec![155.into(), 75.into(), 165.into(), 85.into()],
        "Contents" => Object::string_literal("root note"),
    });
    let popup_id = document.new_object_id();
    let reply_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "P" => page_id,
        "Rect" => vec![45.into(), 75.into(), 55.into(), 85.into()],
        "Contents" => Object::string_literal("reply body"),
        "IRT" => root_id,
        "Popup" => popup_id,
    });
    document.objects.insert(
        popup_id,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Popup",
            "P" => page_id,
            "Rect" => vec![35.into(), 65.into(), 65.into(), 95.into()],
            "Parent" => reply_id,
        }
        .into(),
    );
    document.objects.insert(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
            "Contents" => content_id,
            "Annots" => vec![root_id.into(), reply_id.into(), popup_id.into()],
        }
        .into(),
    );
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    // The root's centre (160) is on the right half; its reply sits on the left.
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120},"contentTransform":{"scale":1,"translateX":0,"translateY":0}},{"cropRect":{"x":0,"y":0,"width":100,"height":120},"contentTransform":{"scale":1,"translateX":-100,"translateY":0}}]}]}"#,
    )
    .unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let pages = split.get_pages();
    let annotations = |page_number: u32| -> Vec<(lopdf::ObjectId, Dictionary)> {
        let page = split.get_dictionary(pages[&page_number]).unwrap();
        let Ok(annots) = page.get(b"Annots") else {
            return Vec::new();
        };
        split
            .dereference(annots)
            .unwrap()
            .1
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                let (id, object) = split.dereference(entry).unwrap();
                (id.unwrap(), object.as_dict().unwrap().clone())
            })
            .collect()
    };
    let contents = |dictionary: &Dictionary| {
        dictionary
            .get(b"Contents")
            .map(|value| value.as_str().unwrap().to_vec())
    };
    assert!(annotations(1).is_empty());

    let right = annotations(2);
    assert_eq!(right.len(), 3);
    let (root, root_dict) = right
        .iter()
        .find(|(_, dictionary)| contents(dictionary).unwrap() == b"root note")
        .unwrap();
    let (reply, reply_dict) = right
        .iter()
        .find(|(_, dictionary)| contents(dictionary).unwrap() == b"reply body")
        .unwrap();
    let (popup, _) = right
        .iter()
        .find(|(_, dictionary)| dictionary.get(b"Subtype").unwrap().as_name().unwrap() == b"Popup")
        .unwrap();
    let page_id = pages[&2];
    assert_eq!(
        root_dict.get(b"P").unwrap().as_reference().unwrap(),
        page_id
    );
    assert_eq!(
        reply_dict.get(b"IRT").unwrap().as_reference().unwrap(),
        *root
    );
    assert_eq!(
        reply_dict.get(b"Popup").unwrap().as_reference().unwrap(),
        *popup
    );
    assert_eq!(
        split
            .get_dictionary(*popup)
            .unwrap()
            .get(b"Parent")
            .unwrap()
            .as_reference()
            .unwrap(),
        *reply
    );

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

/// A 200 pt page holding a note whose centre lies in the right half and its
/// reply in the left half. With `indirect_subtype`, the note's /Subtype is an
/// indirect name object, as some writers emit it.
fn save_thread_pdf(path: &Path, indirect_subtype: bool) {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
    let subtype = Object::Name(b"Text".to_vec());
    let subtype = if indirect_subtype {
        Object::Reference(document.add_object(subtype))
    } else {
        subtype
    };
    let root_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => subtype,
        "P" => page_id,
        "Rect" => vec![145.into(), 45.into(), 156.into(), 55.into()],
        "Contents" => Object::string_literal("root note"),
    });
    let reply_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "P" => page_id,
        "Rect" => vec![40.into(), 45.into(), 50.into(), 55.into()],
        "Contents" => Object::string_literal("reply body"),
        "IRT" => root_id,
    });
    document.objects.insert(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
            "Annots" => vec![Object::Reference(root_id), Object::Reference(reply_id)],
        }
        .into(),
    );
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(path).unwrap();
}

/// Annotation dictionaries of one output page, each with its own object id.
fn split_page_annotations(
    split: &Document,
    page_number: u32,
) -> Vec<(lopdf::ObjectId, Dictionary)> {
    let page = split
        .get_dictionary(split.get_pages()[&page_number])
        .unwrap();
    let Ok(annots) = page.get(b"Annots") else {
        return Vec::new();
    };
    split
        .dereference(annots)
        .unwrap()
        .1
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let (id, object) = split.dereference(entry).unwrap();
            (id.unwrap(), object.as_dict().unwrap().clone())
        })
        .collect()
}

/// Assert that each output page of a thread split holds its whole thread on
/// the half that holds the root's centre, with `/P` naming that half.
fn assert_thread_on_right_half_only(split: &Document) {
    let pages = split.get_pages();
    assert!(split_page_annotations(split, 1).is_empty());
    let right = split_page_annotations(split, 2);
    assert_eq!(right.len(), 2);
    for (_, dictionary) in &right {
        assert_eq!(
            dictionary.get(b"P").and_then(Object::as_reference).unwrap(),
            pages[&2]
        );
    }
}

#[test]
fn split_pages_keeps_a_legacy_point_marker_a_note_on_its_half() {
    let input = path("split-legacy-input", "pdf");
    let output = path("split-legacy-output", "pdf");
    let instructions = path("split-legacy-instructions", "json");
    let parsed = path("split-legacy-parsed", "jsonl");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
    let appearance = document.add_object(Stream::new(
        dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 2.into(), 2.into()]},
        Vec::new(),
    ));
    let popup_id = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Popup", "P" => page_id,
        "Rect" => vec![30.into(), 60.into(), 80.into(), 100.into()],
        "Contents" => Object::string_literal("Legacy popup"),
    });
    let root_id = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "P" => page_id,
        "Rect" => vec![48.9.into(), 49.into(), 51.1.into(), 51.2.into()],
        "Contents" => Object::string_literal("Legacy marker"),
        "AP" => dictionary! {"N" => appearance},
        "Popup" => popup_id,
    });
    document
        .get_dictionary_mut(popup_id)
        .unwrap()
        .set("Parent", root_id);
    document.objects.insert(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
            "Annots" => vec![Object::Reference(root_id), Object::Reference(popup_id)],
        }
        .into(),
    );
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    // The marker is 2.2 pt on a 200 pt page but 4.4% of a 100 pt half, the
    // size a split must still read as a note.
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120},"contentTransform":{"scale":1,"translateX":0,"translateY":0}},{"cropRect":{"x":0,"y":0,"width":100,"height":120},"contentTransform":{"scale":1,"translateX":-100,"translateY":0}}]}]}"#,
    )
    .unwrap();

    run_split_pages(&input, &output, &instructions);

    let parse_annotations = |input: &Path, output: &Path| {
        let result = requests::run(
            Op::ParseAnnotationsToSink,
            &[input],
            Some(output),
            0,
            &[],
            "D:20261011000000Z".as_bytes(),
        );
        assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    };
    parse_annotations(&output, &parsed);
    let notes = std::fs::read_to_string(&parsed)
        .unwrap()
        .lines()
        .skip(1)
        .flat_map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["entries"]
                .as_array()
                .unwrap()
                .clone()
        })
        .filter(|entry| entry["contents"] == "Legacy marker")
        .map(|entry| {
            (
                entry["kind"].as_str().map(str::to_string),
                entry["pageIndex"].as_u64(),
            )
        })
        .collect::<Vec<_>>();
    // Only the left half holds the marker, and the reader admits it as a note.
    assert_eq!(notes, [(Some("note".to_string()), Some(0))]);
}

#[test]
fn split_pages_places_a_crop_only_thread_on_the_half_that_holds_its_root() {
    let input = path("split-crop-only-thread-input", "pdf");
    let output = path("split-crop-only-thread-output", "pdf");
    let instructions = path("split-crop-only-thread-instructions", "json");
    save_thread_pdf(&input, false);
    // Crop-only outputs keep the content, so no content transform is given.
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120}},{"cropRect":{"x":100,"y":0,"width":100,"height":120}}]}]}"#,
    )
    .unwrap();

    run_split_pages(&input, &output, &instructions);

    assert_thread_on_right_half_only(&Document::load(&output).unwrap());
}

#[test]
fn split_pages_places_a_thread_whose_note_has_an_indirect_subtype() {
    let input = path("split-indirect-subtype-thread-input", "pdf");
    let output = path("split-indirect-subtype-thread-output", "pdf");
    let instructions = path("split-indirect-subtype-thread-instructions", "json");
    save_thread_pdf(&input, true);
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120},"contentTransform":{"scale":1,"translateX":0,"translateY":0}},{"cropRect":{"x":0,"y":0,"width":100,"height":120},"contentTransform":{"scale":1,"translateX":-100,"translateY":0}}]}]}"#,
    )
    .unwrap();

    run_split_pages(&input, &output, &instructions);

    assert_thread_on_right_half_only(&Document::load(&output).unwrap());
}

/// A 200 x 100 spread with its lower-left corner at `origin`. The left leaf
/// paints blue over x 20..95 and the right leaf red over x 100..180. A centred
/// left output gets the 100 pt box x 7.5..107.5, which holds all three notes:
/// `margin` at x = 10 beside the left leaf, `gutter` at x = 97.5 between the
/// leaves, and `right` at x = 104 on the right leaf. Returns the page content.
fn save_clip_spread(path: &Path, origin: (i64, i64), rotate: i64) -> Vec<u8> {
    let (x, y) = origin;
    let content = format!(
        "0 0 1 rg {} {} 75 80 re f 1 0 0 rg {} {} 80 80 re f",
        x + 20,
        y + 10,
        x + 100,
        y + 10
    )
    .into_bytes();
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
    let content_id = document.add_object(Stream::new(dictionary! {}, content.clone()));
    let notes = [("margin", 5, 15), ("gutter", 93, 102), ("right", 99, 109)]
        .map(|(name, left, right)| {
            Object::Reference(document.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "P" => page_id,
                "Rect" => vec![(x + left).into(), (y + 45).into(), (x + right).into(), (y + 55).into()],
                "Contents" => Object::string_literal(name),
            }))
        })
        .to_vec();
    document.objects.insert(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![x.into(), y.into(), (x + 200).into(), (y + 100).into()],
            "Rotate" => rotate,
            "Contents" => content_id,
            "Annots" => notes,
        }
        .into(),
    );
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(path).unwrap();
    content
}

/// Splits a `save_clip_spread` source with the two `outputs` of its one page.
fn split_clip_spread(origin: (i64, i64), rotate: i64, outputs: serde_json::Value) -> Document {
    let input = path("split-clip-input", "pdf");
    let output = path("split-clip-output", "pdf");
    let instructions = path("split-clip-instructions", "json");
    save_clip_spread(&input, origin, rotate);
    write(
        &instructions,
        serde_json::json!({"pages": [{
            "sourcePageIndex": 0, "rotationQuarterTurns": 0, "outputs": outputs,
        }]})
        .to_string(),
    )
    .unwrap();
    run_split_pages(&input, &output, &instructions);
    let split = Document::load(&output).unwrap();
    for file in [input, output, instructions] {
        let _ = remove_file(file);
    }
    split
}

/// The page's decoded content, one `operands operator` string per operation.
fn page_operations(document: &Document, page_number: u32) -> Vec<String> {
    let content = document.get_page_content(document.get_pages()[&page_number]);
    lopdf::content::Content::decode_strict(&content)
        .unwrap()
        .operations
        .iter()
        .map(|operation| {
            let mut parts = operation
                .operands
                .iter()
                .map(|operand| operand.as_float().unwrap().to_string())
                .collect::<Vec<_>>();
            parts.push(operation.operator.clone());
            parts.join(" ")
        })
        .collect()
}

fn page_boxes(document: &Document, page_number: u32) -> [Vec<f32>; 2] {
    let page = document
        .get_dictionary(document.get_pages()[&page_number])
        .unwrap();
    [b"MediaBox".as_slice(), b"CropBox".as_slice()].map(|key| {
        page.get(key)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_float().unwrap())
            .collect()
    })
}

/// The notes listed on one output page, by their text, in name order.
fn page_notes(document: &Document, page_number: u32) -> Vec<String> {
    let mut notes = split_page_annotations(document, page_number)
        .iter()
        .map(|(_, note)| {
            String::from_utf8(note.get(b"Contents").unwrap().as_str().unwrap().to_vec()).unwrap()
        })
        .collect::<Vec<_>>();
    notes.sort();
    notes
}

const BLUE: [u8; 3] = [0, 0, 255];
const RED: [u8; 3] = [255, 0, 0];

/// A centred leaf gets a page box wider than the crop it owns. With a source
/// clip the facing leaf's paint and notes stay off it, while a note in no
/// leaf's clip stays wherever a box holds it. The clip is written in the
/// page's own unrotated user space whatever its origin or `/Rotate`.
#[test]
fn split_pages_clips_each_output_to_the_source_rect_it_owns() {
    for (origin, rotate) in [
        ((0, 0), 0),
        ((50, 30), 0),
        ((0, 0), 90),
        ((0, 0), 180),
        ((0, 0), 270),
    ] {
        let (x, y) = (origin.0 as f64, origin.1 as f64);
        let rect = |left: f64, width: f64| serde_json::json!({"x": x + left, "y": y, "width": width, "height": 100});
        let mut split = split_clip_spread(
            origin,
            rotate,
            serde_json::json!([
                {"cropRect": rect(7.5, 100.0), "sourceClipRect": rect(20.0, 75.0)},
                {"cropRect": rect(90.0, 100.0), "sourceClipRect": rect(100.0, 80.0)},
            ]),
        );
        let case = format!("origin {origin:?} rotate {rotate}");
        let source = [
            "0 0 1 rg".to_string(),
            format!("{} {} 75 80 re", x + 20.0, y + 10.0),
            "f".to_string(),
            "1 0 0 rg".to_string(),
            format!("{} {} 80 80 re", x + 100.0, y + 10.0),
            "f".to_string(),
        ];
        for (page, clip_left, clip_width, box_left) in
            [(1, 20.0, 75.0, 7.5), (2, 100.0, 80.0, 90.0)]
        {
            let mut expected = vec![
                "q".to_string(),
                format!("{} {y} {clip_width} 100 re", x + clip_left),
                "W".to_string(),
                "n".to_string(),
            ];
            expected.extend(source.iter().cloned());
            expected.push("Q".to_string());
            assert_eq!(page_operations(&split, page), expected, "{case}");
            let page_box = vec![
                (x + box_left) as f32,
                y as f32,
                (x + box_left + 100.0) as f32,
                (y + 100.0) as f32,
            ];
            assert_eq!(
                page_boxes(&split, page),
                [page_box.clone(), page_box],
                "{case}"
            );
            assert_eq!(
                split
                    .get_dictionary(split.get_pages()[&page])
                    .unwrap()
                    .get(b"Rotate")
                    .unwrap()
                    .as_i64()
                    .unwrap(),
                rotate,
                "{case}"
            );
        }
        // The left box reaches x = 107.5, past the red paint that starts at 100.
        assert!(
            review_color_pixels(&mut split, 1, BLUE) >= 74 * 80,
            "{case}"
        );
        assert_eq!(review_color_pixels(&mut split, 1, RED), 0, "{case}");
        assert_eq!(review_color_pixels(&mut split, 2, BLUE), 0, "{case}");
        assert_eq!(review_color_pixels(&mut split, 2, RED), 80 * 80, "{case}");
        // Both boxes hold the gutter note and no clip does, so both list it,
        // as they would without clips. The right leaf's clip holds `right`.
        assert_eq!(page_notes(&split, 1), ["gutter", "margin"], "{case}");
        assert_eq!(page_notes(&split, 2), ["gutter", "right"], "{case}");
    }
}

/// The clip is in source space, so it is written after the placement and cuts
/// the scaled content, and note ownership reads it there too.
#[test]
fn split_pages_clips_a_scaled_output_after_its_placement() {
    let page_box = serde_json::json!({"x": 0, "y": 0, "width": 200, "height": 200});
    // Each crop doubled and centred in a 200 pt box: 20..95 lands on 25..175.
    let outputs = |clipped: bool| {
        let mut outputs = serde_json::json!([
            {"cropRect": page_box, "contentTransform": {"scale": 2, "translateX": -15, "translateY": 0}},
            {"cropRect": page_box, "contentTransform": {"scale": 2, "translateX": -180, "translateY": 0}},
        ]);
        if clipped {
            outputs[0]["sourceClipRect"] =
                serde_json::json!({"x": 20, "y": 0, "width": 75, "height": 100});
            outputs[1]["sourceClipRect"] =
                serde_json::json!({"x": 100, "y": 0, "width": 80, "height": 100});
        }
        outputs
    };
    let mut split = split_clip_spread((0, 0), 0, outputs(true));
    assert_eq!(
        page_operations(&split, 1)[..5],
        ["q", "2 0 0 2 -15 0 cm", "20 0 75 100 re", "W", "n"]
    );
    assert_eq!(
        page_operations(&split, 2)[..5],
        ["q", "2 0 0 2 -180 0 cm", "100 0 80 100 re", "W", "n"]
    );
    assert_eq!(
        page_boxes(&split, 1),
        [vec![0.0, 0.0, 200.0, 200.0], vec![0.0, 0.0, 200.0, 200.0]]
    );
    assert_eq!(review_color_pixels(&mut split, 1, BLUE), 150 * 160);
    assert_eq!(review_color_pixels(&mut split, 1, RED), 0);
    assert_eq!(review_color_pixels(&mut split, 2, BLUE), 0);
    assert_eq!(review_color_pixels(&mut split, 2, RED), 160 * 160);
    // `right` lands on (193, 100) of the left output: in its box, yet on the
    // right leaf's clip. The margin and gutter notes are in no clip.
    assert_eq!(page_notes(&split, 1), ["gutter", "margin"]);
    assert_eq!(page_notes(&split, 2), ["gutter", "right"]);

    // Without a clip the same outputs are written as before: the facing
    // leaf's paint and note reach the left box.
    let mut unclipped = split_clip_spread((0, 0), 0, outputs(false));
    assert_eq!(
        page_operations(&unclipped, 1)[..3],
        ["q", "2 0 0 2 -15 0 cm", "0 0 1 rg"]
    );
    assert_eq!(review_color_pixels(&mut unclipped, 1, RED), 15 * 160);
    assert_eq!(page_notes(&unclipped, 1), ["gutter", "margin", "right"]);
    assert_eq!(page_notes(&unclipped, 2), ["gutter", "right"]);
}

/// An output with neither a transform nor a clip keeps the source page's own
/// content stream, unwrapped.
#[test]
fn split_pages_without_a_clip_keeps_the_source_content_unwrapped() {
    let input = path("split-no-clip-source", "pdf");
    let content = save_clip_spread(&input, (0, 0), 0);
    let _ = remove_file(input);
    let split = split_clip_spread(
        (0, 0),
        0,
        serde_json::json!([
            {"cropRect": {"x": 7.5, "y": 0, "width": 100, "height": 100}},
            {"cropRect": {"x": 90, "y": 0, "width": 100, "height": 100}},
        ]),
    );
    for page in [1, 2] {
        let contents = split
            .get_dictionary(split.get_pages()[&page])
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_reference()
            .unwrap();
        assert_eq!(
            split
                .get_object(contents)
                .unwrap()
                .as_stream()
                .unwrap()
                .content,
            content
        );
    }
    // Each output lists every note its box holds.
    assert_eq!(page_notes(&split, 1), ["gutter", "margin", "right"]);
    assert_eq!(page_notes(&split, 2), ["gutter", "right"]);
}

#[test]
fn split_pages_refuses_an_empty_source_clip() {
    let input = path("split-empty-clip-input", "pdf");
    let output = path("split-empty-clip-output", "pdf");
    let instructions = path("split-empty-clip-instructions", "json");
    save_clip_spread(&input, (0, 0), 0);
    write(
        &instructions,
        r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":100},"sourceClipRect":{"x":20,"y":0,"width":0,"height":100}}]}]}"#,
    )
    .unwrap();

    let result = run_split_pages_output(&input, &output, &instructions);

    assert!(!result.is_ok());
    assert!(!output.exists());
    for file in [input, instructions] {
        let _ = remove_file(file);
    }
}

/// A 200 x 120 page holding one /Text note with `rect`, as a split reads it.
fn save_note_pdf(path: &Path, rect: [i64; 4]) {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();
    let note_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "P" => page_id,
        "Rect" => rect.map(Object::Integer).to_vec(),
        "Contents" => Object::string_literal("split note"),
    });
    document.objects.insert(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
            "Annots" => vec![Object::Reference(note_id)],
        }
        .into(),
    );
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(path).unwrap();
}

#[test]
fn split_pages_refuses_a_supported_note_wider_than_its_output_page() {
    for incremental in [false, true] {
        let input = path("split-wide-note-input", "pdf");
        let output = path("split-wide-note-output", "pdf");
        let instructions = path("split-wide-note-instructions", "json");
        // The 11 pt note is supported on its 200 pt page; a 10 pt crop cannot keep it a note.
        save_note_pdf(&input, [0, 45, 11, 55]);
        write(
            &instructions,
            r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":10,"height":120}}]}]}"#,
        )
        .unwrap();
        let result = run_split_pages_output(&input, &output, &instructions);

        assert!(
            !result.is_ok(),
            "incremental {incremental}: a supported note was split onto a page it cannot fit"
        );
        for file in [input, output, instructions] {
            let _ = remove_file(file);
        }
    }
}

/// A preserved page keeps a remote GoToR link as a remote link, even when the
/// source defines a local destination with the same name. The link's `/D` names
/// a page of the other file, so it is not rebound to this document's catalog.
#[test]
fn split_pages_keeps_a_remote_link_remote_when_a_local_destination_shares_its_name() {
    for defines_local_destination in [false, true] {
        let input = path("split-remote-link-input", "pdf");
        let output = path("split-remote-link-output", "pdf");
        let instructions = path("split-remote-link-instructions", "json");
        let (mut document, catalog_id, page_id) =
            save_single_page_pdf(&input, Stream::new(dictionary! {}, b"".to_vec()));
        if defines_local_destination {
            document.get_dictionary_mut(catalog_id).unwrap().set(
                "Dests",
                dictionary! {
                    "target" => vec![
                        Object::Reference(page_id),
                        "XYZ".into(),
                        100.into(),
                        60.into(),
                        0.into(),
                    ],
                },
            );
        }
        let link_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "P" => page_id,
            "Rect" => vec![20.into(), 20.into(), 80.into(), 40.into()],
            "A" => dictionary! {
                "S" => "GoToR",
                "F" => Object::string_literal("other.pdf"),
                "D" => Object::string_literal("target"),
            },
        });
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(link_id)]);
        document.save(&input).unwrap();
        write(
            &instructions,
            r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120},"contentTransform":{"scale":0.5,"translateX":10,"translateY":20}}]}]}"#,
        )
        .unwrap();

        run_split_pages(&input, &output, &instructions);

        let split = Document::load(&output).unwrap();
        let annotations = split_page_annotations(&split, 1);
        assert_eq!(annotations.len(), 1);
        let link = &annotations[0].1;
        assert!(
            !link.has(b"Dest"),
            "a remote link gained a local destination"
        );
        let action = link.get(b"A").unwrap().as_dict().unwrap();
        assert_eq!(action.get(b"S").unwrap().as_name().unwrap(), b"GoToR");
        assert_eq!(action.get(b"F").unwrap().as_str().unwrap(), b"other.pdf");
        assert_eq!(action.get(b"D").unwrap().as_str().unwrap(), b"target");
        for file in [input, output, instructions] {
            let _ = remove_file(file);
        }
    }
}

/// A legacy marker that navigates still reads as a note on its half after a
/// split. Its named or GoTo destination must not gain a page reference, which
/// the note recovery would follow into the page tree and read as foreign.
#[test]
fn split_pages_keeps_a_legacy_marker_with_navigation_a_note() {
    for named_by_action in [false, true] {
        let input = path("split-legacy-navigation-input", "pdf");
        let output = path("split-legacy-navigation-output", "pdf");
        let instructions = path("split-legacy-navigation-instructions", "json");
        let parsed = path("split-legacy-navigation-parsed", "jsonl");
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let page_id = document.new_object_id();
        let appearance = document.add_object(Stream::new(
            dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 2.into(), 2.into()]},
            Vec::new(),
        ));
        let popup_id = document.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Popup", "P" => page_id,
            "Rect" => vec![30.into(), 60.into(), 80.into(), 100.into()],
        });
        let target = Object::string_literal("target");
        let navigation = if named_by_action {
            ("A", dictionary! {"S" => "GoTo", "D" => target}.into())
        } else {
            ("Dest", target)
        };
        let root_id = document.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "P" => page_id,
            "Rect" => vec![48.9.into(), 49.into(), 51.1.into(), 51.2.into()],
            "Contents" => Object::string_literal("Legacy marker"),
            "AP" => dictionary! {"N" => appearance},
            "Popup" => popup_id,
            navigation.0 => navigation.1,
        });
        document
            .get_dictionary_mut(popup_id)
            .unwrap()
            .set("Parent", root_id);
        document.objects.insert(
            page_id,
            dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
                "Annots" => vec![Object::Reference(root_id), Object::Reference(popup_id)],
            }
            .into(),
        );
        document.objects.insert(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }
            .into(),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "Dests" => dictionary! {
                "target" => vec![
                    Object::Reference(page_id),
                    "XYZ".into(),
                    100.into(),
                    60.into(),
                    0.into(),
                ],
            },
        });
        document.trailer.set("Root", catalog_id);
        document.save(&input).unwrap();
        write(
            &instructions,
            r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":120},"contentTransform":{"scale":1,"translateX":0,"translateY":0}},{"cropRect":{"x":0,"y":0,"width":100,"height":120},"contentTransform":{"scale":1,"translateX":-100,"translateY":0}}]}]}"#,
        )
        .unwrap();

        run_split_pages(&input, &output, &instructions);

        let result = requests::run(
            Op::ParseAnnotationsToSink,
            &[&output],
            Some(&parsed),
            0,
            &[],
            "D:20261011000000Z".as_bytes(),
        );
        assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
        let notes = std::fs::read_to_string(&parsed)
            .unwrap()
            .lines()
            .skip(1)
            .flat_map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["entries"]
                    .as_array()
                    .unwrap()
                    .clone()
            })
            .filter(|entry| entry["contents"] == "Legacy marker")
            .map(|entry| {
                (
                    entry["kind"].as_str().map(str::to_string),
                    entry["pageIndex"].as_u64(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(notes, [(Some("note".to_string()), Some(0))]);
        for file in [input, output, instructions, parsed] {
            let _ = remove_file(file);
        }
    }
}

/// A source whose catalog carries what a lossless split must keep: outlines,
/// named destinations, page labels, viewer preferences, language, metadata and
/// valid optional content. Its Info has a title and an author.
fn save_rich_catalog_source(path: &Path) {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let content_id = document.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
        "Contents" => content_id,
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let group_id = document.add_object(dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal("Layer"),
    });
    let properties_id = document.add_object(dictionary! {
        "OCGs" => vec![Object::Reference(group_id)],
        "D" => dictionary! {
            "Order" => vec![Object::Reference(group_id)],
            "ON" => vec![Object::Reference(group_id)],
        },
    });
    let outlines_id = document.add_object(dictionary! {"Type" => "Outlines", "Count" => 0});
    let metadata_id = document.add_object(Stream::new(
        dictionary! {"Type" => "Metadata", "Subtype" => "XML"},
        b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"/>".to_vec(),
    ));
    let info_id = document.add_object(dictionary! {
        "Title" => Object::string_literal("Rich source"),
        "Author" => Object::string_literal("Source author"),
    });
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => outlines_id,
        "Names" => dictionary! {
            "Dests" => dictionary! {
                "Names" => vec![
                    Object::string_literal("start"),
                    Object::Array(vec![Object::Reference(page_id), "Fit".into()]),
                ],
            },
        },
        "PageLabels" => dictionary! {"Nums" => vec![0.into(), dictionary! {"S" => "D"}.into()]},
        "ViewerPreferences" => dictionary! {"DisplayDocTitle" => true},
        "Lang" => Object::string_literal("en-US"),
        "Metadata" => metadata_id,
        "OCProperties" => properties_id,
    });
    document.trailer.set("Root", catalog_id);
    document.trailer.set("Info", info_id);
    document.save(path).unwrap();
}

fn split_catalog_keys(split: &Document) -> Vec<Vec<u8>> {
    let catalog_id = split.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let mut keys: Vec<Vec<u8>> = split
        .get_dictionary(catalog_id)
        .unwrap()
        .iter()
        .map(|(key, _)| key.clone())
        .collect();
    keys.sort();
    keys
}

#[test]
fn split_pages_keeps_the_source_catalog_and_info_by_default() {
    let input = path("split-default-catalog-input", "pdf");
    let output = path("split-default-catalog-output", "pdf");
    let instructions = path("split-default-catalog-instructions", "json");
    save_rich_catalog_source(&input);
    write(&instructions, r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120}}]}]}"#).unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let keys = split_catalog_keys(&split);
    for key in [
        &b"Outlines"[..],
        b"Names",
        b"PageLabels",
        b"ViewerPreferences",
        b"Lang",
        b"Metadata",
        b"OCProperties",
    ] {
        assert!(
            keys.iter().any(|kept| kept == key),
            "the lossless split keeps /{} from the source catalog",
            String::from_utf8_lossy(key)
        );
    }
    assert_eq!(split.get_pages().len(), 1);
    let info_id = split.trailer.get(b"Info").unwrap().as_reference().unwrap();
    let info = split.get_dictionary(info_id).unwrap();
    assert_eq!(
        info.get(b"Title").unwrap().as_str().unwrap(),
        b"Rich source"
    );
    assert_eq!(
        info.get(b"Author").unwrap().as_str().unwrap(),
        b"Source author"
    );

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

#[test]
fn split_pages_assembly_keeps_page_dependencies_and_stamp_only_info() {
    let input = path("split-assembly-catalog-input", "pdf");
    let output = path("split-assembly-catalog-output", "pdf");
    let instructions = path("split-assembly-catalog-instructions", "json");
    save_rich_catalog_source(&input);
    write(&instructions, r#"{"catalog":"assembly","provenanceStampHex":"5445535453544d50","pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120}}]}]}"#).unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    assert_eq!(
        split_catalog_keys(&split),
        vec![
            b"Names".to_vec(),
            b"OCProperties".to_vec(),
            b"Outlines".to_vec(),
            b"PageLabels".to_vec(),
            b"Pages".to_vec(),
            b"Type".to_vec()
        ]
    );
    assert_eq!(split.get_pages().len(), 1);
    assert!(split.trailer.get(b"ID").is_err());
    let info_id = split.trailer.get(b"Info").unwrap().as_reference().unwrap();
    let info = split.get_dictionary(info_id).unwrap();
    assert_eq!(info.len(), 1);
    assert_eq!(
        info.get(b"EVBScanCleanup").unwrap().as_str().unwrap(),
        b"5445535453544d50"
    );

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

/// The public synthetic three-page catalog_probe.py source from review-b6h.
/// It includes labels, destinations, forms, tags, Info and two disjoint OCGs.
fn review_catalog_source() -> Document {
    let hex = include_str!("../fixtures/scan-cleanup-catalog.pdf.hex");
    let bytes = hex.split_whitespace().collect::<String>();
    let bytes = bytes
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect::<Vec<_>>();
    Document::load_mem(&bytes).unwrap()
}

fn review_split(source: &mut Document, order: &[usize], assembly: bool, stamp: bool) -> Document {
    let input = path("review-catalog-input", "pdf");
    let output = path("review-catalog-output", "pdf");
    let instructions = path("review-catalog-instructions", "json");
    source.save(&input).unwrap();
    let mut value = serde_json::json!({"pages": order.iter().map(|index| serde_json::json!({
        "sourcePageIndex": index, "rotationQuarterTurns": 0,
        "outputs": [{"cropRect": {"x": 0, "y": 0, "width": 200, "height": 120},
            "contentTransform": {"scale": 1, "translateX": 0, "translateY": 0}}]
    })).collect::<Vec<_>>()});
    if assembly {
        value["catalog"] = "assembly".into();
    }
    if stamp {
        value["provenanceStampHex"] = "54455354".into();
    }
    write(&instructions, value.to_string()).unwrap();
    run_split_pages(&input, &output, &instructions);
    let split = Document::load(&output).unwrap();
    for file in [input, output, instructions] {
        let _ = remove_file(file);
    }
    split
}

#[test]
fn split_pages_accepts_forms_without_a_readable_field_list() {
    for fields in [None, Some(Object::Null), Some(Object::Integer(7))] {
        let mut source = review_catalog_source();
        let mut form = dictionary! {"DA" => Object::string_literal("/Helv 12 Tf 0 g")};
        if let Some(fields) = fields {
            form.set("Fields", fields);
        }
        source.catalog_mut().unwrap().set("AcroForm", form);
        for assembly in [false, true] {
            let mut split = review_split(&mut source, &[0], assembly, false);
            let input = path("empty-form-source", "pdf");
            let output = path("empty-form-output", "pdf");
            let instructions = path("empty-form-overlay", "json");
            source.save(&input).unwrap();
            split.save(&output).unwrap();
            write(
                &instructions,
                serde_json::json!({"pages": [{
                    "sourcePageIndex": 0, "outputPageIndex": 0,
                    "matrix": [1, 0, 0, 1, 0, 0], "linkOnly": true
                }]})
                .to_string(),
            )
            .unwrap();
            let result = requests::run(
                Op::OverlayTextFile,
                &[&output, &input],
                Some(&output),
                0,
                &[],
                &requests::payload(&instructions),
            );
            assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
            let output_document = Document::load(&output).unwrap();
            let form = output_document
                .dereference(output_document.catalog().unwrap().get(b"AcroForm").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            assert!(form.get(b"Fields").unwrap().as_array().unwrap().is_empty());
            assert_eq!(
                form.get(b"DA").unwrap().as_str().unwrap(),
                b"/Helv 12 Tf 0 g"
            );
            for file in [input, output, instructions] {
                let _ = remove_file(file);
            }
        }
    }
}

#[test]
fn split_pages_cross_page_reply_targets_the_listed_output_note() {
    for order in [&[0, 1, 2][..], &[2, 0][..]] {
        let mut source = review_catalog_source();
        let target = source.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "P" => (5, 0),
            "Rect" => vec![100.into(), 60.into(), 120.into(), 80.into()],
            "Contents" => Object::string_literal("other-root"),
        });
        source
            .get_dictionary_mut((5, 0))
            .unwrap()
            .set("Annots", vec![Object::Reference(target)]);
        source
            .get_dictionary_mut((21, 0))
            .unwrap()
            .set("IRT", target);
        let split = review_split(&mut source, order, false, false);
        let annotations = (1..=order.len() as u32)
            .flat_map(|number| split_page_annotations(&split, number))
            .collect::<Vec<_>>();
        let (root, _) = annotations
            .iter()
            .find(|(_, annotation)| {
                annotation.get(b"Contents").and_then(Object::as_str).ok() == Some(b"other-root")
            })
            .unwrap();
        let (_, reply) = annotations
            .iter()
            .find(|(_, annotation)| annotation.has(b"IRT"))
            .unwrap();
        assert_eq!(
            reply.get(b"IRT").unwrap().as_reference().unwrap(),
            *root,
            "the cross-page reply must target the listed note, never an unlisted twin"
        );
    }
}

#[test]
fn split_pages_keeps_text_from_cyclic_annotation_threads() {
    for key in ["IRT", "Parent"] {
        for self_link in [false, true] {
            let mut source = review_catalog_source();
            let page = source.get_pages()[&1];
            let first = source.new_object_id();
            let second = source.new_object_id();
            for (id, related, text) in [
                (first, if self_link { first } else { second }, "first"),
                (second, first, "second"),
            ] {
                let mut note = dictionary! {"Subtype" => "Text", "P" => page,
                "Rect" => vec![10.into(), 20.into(), 26.into(), 36.into()],
                "Contents" => Object::string_literal(text)};
                note.set(key, related);
                source.set_object(id, note);
            }
            source.get_dictionary_mut(page).unwrap().set(
                "Annots",
                vec![Object::Reference(first), Object::Reference(second)],
            );
            let split = review_split(&mut source, &[0], false, false);
            let text = split_page_annotations(&split, 1)
                .iter()
                .map(|(_, note)| note.get(b"Contents").unwrap().as_str().unwrap().to_vec())
                .collect::<Vec<_>>();
            assert_eq!(text, [b"first".to_vec(), b"second".to_vec()]);
        }
    }
}

#[test]
fn split_pages_keeps_choice_options_when_widgets_are_pruned_or_duplicated() {
    for field_type in ["Ch", "Btn"] {
        for inherited in [false, true] {
            let mut source = review_catalog_source();
            let field = source.new_object_id();
            let parent = source.new_object_id();
            let mut kids = Vec::new();
            for page in source.get_pages().values() {
                let widget = source
                    .add_object(dictionary! {"Subtype" => "Widget", "Parent" => field,
                    "P" => *page, "Rect" => vec![10.into(), 20.into(), 26.into(), 36.into()]});
                source
                    .get_dictionary_mut(*page)
                    .unwrap()
                    .set("Annots", vec![Object::Reference(widget)]);
                kids.push(Object::Reference(widget));
            }
            let options = vec![
                Object::string_literal("A"),
                Object::string_literal("B"),
                Object::string_literal("C"),
            ];
            let mut dictionary = dictionary! {"T" => Object::string_literal("choice"), "Opt" => options.clone(), "Kids" => kids};
            let root = if inherited {
                dictionary.set("Parent", parent);
                source.set_object(
                    parent,
                    dictionary! {"FT" => field_type, "Kids" => vec![Object::Reference(field)]},
                );
                parent
            } else {
                dictionary.set("FT", field_type);
                field
            };
            source.set_object(field, dictionary);
            source.catalog_mut().unwrap().set(
                "AcroForm",
                dictionary! {"Fields" => vec![Object::Reference(root)]},
            );
            for order in [&[2, 0][..], &[0, 1, 0, 2][..]] {
                let split = review_split(&mut source, order, false, false);
                let choices = split
                    .objects
                    .values()
                    .filter_map(|object| object.as_dict().ok())
                    .filter_map(|field| field.get(b"Opt").ok())
                    .collect::<Vec<_>>();
                let expected = if field_type == "Ch" {
                    options.clone()
                } else {
                    (0..3)
                        .flat_map(|index| {
                            vec![
                                options[index].clone();
                                order.iter().filter(|page| **page == index).count()
                            ]
                        })
                        .collect()
                };
                assert_eq!(choices, vec![&Object::Array(expected)]);
            }
        }
    }
}

#[test]
fn split_pages_removed_reply_target_keeps_text_without_an_unlisted_clone() {
    let mut source = review_catalog_source();
    let target = source.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "P" => (5, 0),
        "Rect" => vec![100.into(), 60.into(), 120.into(), 80.into()],
        "Contents" => Object::string_literal("other-root"),
    });
    source
        .get_dictionary_mut((5, 0))
        .unwrap()
        .set("Annots", vec![Object::Reference(target)]);
    source
        .get_dictionary_mut((21, 0))
        .unwrap()
        .set("IRT", target);
    let split = review_split(&mut source, &[0], false, false);
    let annotations = split_page_annotations(&split, 1);
    let (_, reply) = annotations
        .iter()
        .find(|(_, annotation)| {
            annotation.get(b"Contents").and_then(Object::as_str).ok() == Some(b"reply")
        })
        .unwrap();
    assert!(
        !reply.has(b"IRT"),
        "a removed target leaves a standalone note with the reply's text"
    );
    assert!(!split
        .objects
        .values()
        .filter_map(|object| object.as_dict().ok())
        .any(
            |annotation| annotation.get(b"Contents").and_then(Object::as_str).ok()
                == Some(b"other-root")
        ));
}

#[test]
fn split_pages_labels_and_navigation_follow_the_output_page_mapping() {
    for assembly in [false, true] {
        for order in [&[2, 0][..], &[2, 0, 2][..]] {
            let split = review_split(&mut review_catalog_source(), order, assembly, true);
            let catalog = split.catalog().unwrap();
            let labels = split
                .dereference(catalog.get(b"PageLabels").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            let nums = split
                .dereference(labels.get(b"Nums").unwrap())
                .unwrap()
                .1
                .as_array()
                .unwrap();
            let prefixes = nums
                .chunks_exact(2)
                .map(|pair| {
                    lopdf::decode_text_string(
                        split
                            .dereference(&pair[1])
                            .unwrap()
                            .1
                            .as_dict()
                            .unwrap()
                            .get(b"P")
                            .unwrap(),
                    )
                    .unwrap()
                })
                .collect::<Vec<_>>();
            assert_eq!(
                prefixes,
                order
                    .iter()
                    .map(|index| ["one", "two", "three"][*index].to_string())
                    .collect::<Vec<_>>()
            );
            let names = split
                .dereference(catalog.get(b"Names").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            let dests = split
                .dereference(names.get(b"Dests").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            let names = split
                .dereference(dests.get(b"Names").unwrap())
                .unwrap()
                .1
                .as_array()
                .unwrap();
            let destinations = names
                .chunks_exact(2)
                .map(|pair| {
                    (
                        pair[0].as_str().unwrap().to_vec(),
                        pair[1].as_array().unwrap()[0].as_reference().unwrap(),
                    )
                })
                .collect::<std::collections::HashMap<_, _>>();
            let pages = split.get_pages();
            assert_eq!(destinations[b"third".as_slice()], pages[&1]);
            assert_eq!(destinations[b"first".as_slice()], pages[&2]);
            assert!(!destinations.contains_key(b"removed".as_slice()));
            let legacy = split
                .dereference(catalog.get(b"Dests").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            assert!(!legacy.has(b"legacy"));
            let outlines = split
                .dereference(catalog.get(b"Outlines").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            let first = split
                .dereference(outlines.get(b"First").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            assert_eq!(
                first.get(b"Dest").unwrap().as_array().unwrap()[0]
                    .as_reference()
                    .unwrap(),
                pages[&2]
            );
            let removed = split
                .dereference(outlines.get(b"Last").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            assert_eq!(removed.get(b"Title").unwrap().as_str().unwrap(), b"removed");
            assert!(
                !removed.has(b"Dest"),
                "retain the heading and children, but neutralize a discarded target"
            );
            if assembly {
                continue;
            }
            let annotations = split_page_annotations(&split, 2);
            let link = annotations
                .iter()
                .find(|(_, annotation)| {
                    annotation.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Link")
                })
                .unwrap();
            assert_eq!(
                link.1.get(b"Dest").unwrap().as_array().unwrap()[0]
                    .as_reference()
                    .unwrap(),
                pages[&1]
            );
        }
    }
}

#[test]
fn split_pages_numeric_label_ranges_keep_the_source_number_after_reorder() {
    let mut source = review_catalog_source();
    let child = source.add_object(dictionary! {"Nums" => vec![0.into(), dictionary! {"S" => "r", "P" => Object::string_literal("pre-"), "St" => 8}.into()]});
    source.catalog_mut().unwrap().set(
        "PageLabels",
        dictionary! {"Kids" => vec![Object::Reference(child)]},
    );
    let split = review_split(&mut source, &[2, 0, 2], true, false);
    let labels = split
        .catalog()
        .unwrap()
        .get(b"PageLabels")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"Nums")
        .unwrap()
        .as_array()
        .unwrap();
    let starts = labels
        .chunks_exact(2)
        .map(|pair| {
            pair[1]
                .as_dict()
                .unwrap()
                .get(b"St")
                .unwrap()
                .as_i64()
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(starts, [10, 8, 10]);
}

#[test]
fn split_pages_form_fields_use_the_widgets_listed_by_retained_pages() {
    for assembly in [false, true] {
        for order in [&[0, 1, 2][..], &[2, 0][..]] {
            let split = review_split(&mut review_catalog_source(), order, assembly, false);
            let form = split
                .dereference(split.catalog().unwrap().get(b"AcroForm").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            let field = split
                .dereference(form.get(b"Fields").unwrap())
                .unwrap()
                .1
                .as_array()
                .unwrap()[0]
                .as_reference()
                .unwrap();
            let (widget, annotation) = (1..=order.len() as u32)
                .flat_map(|page| split_page_annotations(&split, page))
                .find(|(_, annotation)| {
                    annotation.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Widget")
                })
                .unwrap();
            assert_eq!(
                field, widget,
                "the field and page must name the same widget"
            );
            assert!(split.get_pages().values().any(|page| annotation
                .get(b"P")
                .unwrap()
                .as_reference()
                .unwrap()
                == *page));
            assert_eq!(annotation.get(b"V").unwrap().as_str().unwrap(), b"value");
        }
    }
}

#[test]
fn split_pages_never_publishes_disconnected_tags_as_a_marked_document() {
    let mut source = review_catalog_source();
    assert!(source.catalog().unwrap().has(b"StructTreeRoot"));
    for order in [&[0, 0, 2][..], &[2, 0][..]] {
        let split = review_split(&mut source, order, false, false);
        assert!(!split.catalog().unwrap().has(b"StructTreeRoot"));
        assert!(!split.catalog().unwrap().has(b"MarkInfo"));
        for page in split.get_pages().values() {
            assert!(!split.get_dictionary(*page).unwrap().has(b"StructParents"));
            let number = *split
                .get_pages()
                .iter()
                .find(|(_, id)| *id == page)
                .unwrap()
                .0;
            for (_, annotation) in split_page_annotations(&split, number) {
                assert!(!annotation.has(b"StructParent"));
            }
        }
    }
}

#[test]
fn split_pages_field_kids_and_calculation_order_keep_one_connected_graph() {
    let mut source = review_catalog_source();
    let field = source.new_object_id();
    let removed_widget = source.add_object(dictionary! {"Subtype" => "Widget", "Parent" => field, "P" => (4, 0), "Rect" => vec![130.into(), 20.into(), 190.into(), 40.into()]});
    source.set_object(field, dictionary! {"FT" => "Tx", "T" => Object::string_literal("parent"), "Kids" => vec![Object::Reference((27, 0)), Object::Reference(removed_widget)]});
    let widget = source.get_dictionary_mut((27, 0)).unwrap();
    widget.remove(b"FT");
    widget.remove(b"T");
    widget.set("Parent", field);
    source
        .get_dictionary_mut((4, 0))
        .unwrap()
        .set("Annots", vec![Object::Reference(removed_widget)]);
    source.catalog_mut().unwrap().set("AcroForm", dictionary! {"Fields" => vec![Object::Reference(field)], "CO" => vec![Object::Reference(field)]});
    let split = review_split(&mut source, &[0, 0, 2], true, false);
    let form = split
        .catalog()
        .unwrap()
        .get(b"AcroForm")
        .unwrap()
        .as_dict()
        .unwrap();
    let root = form.get(b"Fields").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    assert_eq!(
        form.get(b"CO").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap(),
        root
    );
    let root_field = split.get_dictionary(root).unwrap();
    assert_eq!(root_field.get(b"T").unwrap().as_str().unwrap(), b"parent");
    let kids = root_field.get(b"Kids").unwrap().as_array().unwrap();
    assert_eq!(
        kids.len(),
        1,
        "the discarded page's widget leaves no field child"
    );
    let combined = kids[0].as_reference().unwrap();
    let widgets = split
        .get_dictionary(combined)
        .unwrap()
        .get(b"Kids")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(
        widgets.len(),
        2,
        "both duplicated page widgets remain attached to their one field"
    );
    let listed = (1..=3)
        .flat_map(|page| split_page_annotations(&split, page))
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    for widget in widgets {
        let id = widget.as_reference().unwrap();
        assert!(listed.contains(&id));
        assert_eq!(
            split
                .get_dictionary(id)
                .unwrap()
                .get(b"Parent")
                .unwrap()
                .as_reference()
                .unwrap(),
            combined
        );
    }
}

#[test]
fn split_pages_source_stamp_merges_info_while_assembly_is_stamp_only() {
    let mut source = review_catalog_source();
    let original = source
        .get_dictionary(source.trailer.get(b"Info").unwrap().as_reference().unwrap())
        .unwrap()
        .clone();
    for assembly in [false, true] {
        let split = review_split(&mut source, &[0, 1, 2], assembly, true);
        let info = split
            .get_dictionary(split.trailer.get(b"Info").unwrap().as_reference().unwrap())
            .unwrap();
        assert_eq!(
            info.get(b"EVBScanCleanup").unwrap().as_str().unwrap(),
            b"54455354"
        );
        if assembly {
            assert_eq!(info.len(), 1);
        } else {
            for (key, value) in original.iter() {
                assert_eq!(info.get(key).unwrap(), value);
            }
            let split_id = split.trailer.get(b"ID").unwrap().as_array().unwrap();
            assert_eq!(split_id.len(), 2);
            assert_eq!(split_id[0], split_id[1]);
            assert_eq!(split_id[0].as_str().unwrap().len(), 16);
            assert_ne!(
                split.trailer.get(b"ID").unwrap(),
                source.trailer.get(b"ID").unwrap()
            );
        }
    }
}

fn review_color_pixels(document: &mut Document, page: u32, color: [u8; 3]) -> usize {
    let input = path("review-pixels", "pdf");
    document.save(&input).unwrap();
    let result = Command::new(external_tool::tool_path(
        "PDFTOPPM_PATH",
        "poppler",
        "pdftoppm",
    ))
    .args([
        "-r",
        "72",
        "-singlefile",
        "-hide-annotations",
        "-f",
        &page.to_string(),
        "-l",
        &page.to_string(),
    ])
    .arg(&input)
    .output()
    .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let pixels = result
        .stdout
        .splitn(4, |byte| *byte == b'\n')
        .nth(3)
        .unwrap();
    let count = pixels.chunks_exact(3).filter(|rgb| *rgb == color).count();
    let _ = remove_file(input);
    count
}

#[test]
fn split_pages_assembly_interleave_preserves_optional_content_pixels() {
    let mut source = review_catalog_source();
    assert_eq!(review_color_pixels(&mut source, 1, [255, 0, 0]), 0);
    assert_eq!(review_color_pixels(&mut source, 2, [0, 0, 255]), 4800);
    let mut split = review_split(&mut source, &[0, 1], true, true);
    let primary = path("review-ocg-primary", "pdf");
    let raster = path("review-ocg-raster", "pdf");
    let output = path("review-ocg-interleave", "pdf");
    split.save(&primary).unwrap();
    let mut raster_document = Document::with_version("1.7");
    let pages = raster_document.new_object_id();
    let page = raster_document.add_object(dictionary! {"Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()], "Resources" => dictionary! {}});
    raster_document.set_object(
        pages,
        dictionary! {"Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1},
    );
    let catalog = raster_document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
    raster_document.trailer.set("Root", catalog);
    raster_document.save(&raster).unwrap();
    let result = Command::new(qpdf_path())
        .arg(&primary)
        .args(["--coalesce-contents", "--pages", ".", "1"])
        .arg(&raster)
        .args(["1", ".", "2", "--"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        matches!(result.status.code(), Some(0 | 3)),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut assembled = Document::load(&output).unwrap();
    assert_eq!(
        review_color_pixels(&mut assembled, 1, [255, 0, 0]),
        0,
        "the source's hidden red layer stays hidden"
    );
    assert_eq!(
        review_color_pixels(&mut assembled, 3, [0, 0, 255]),
        4800,
        "the other page's blue layer stays visible"
    );
    assert!(
        result.status.success(),
        "connected forms must interleave without a widget warning: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    for file in [primary, raster, output] {
        let _ = remove_file(file);
    }
}

fn write_review_large_source(input: &Path) {
    write_large_form(input, review_catalog_source());
}

fn write_large_form(input: &Path, mut source: Document) {
    let mut bytes = Vec::new();
    source.save_to(&mut bytes).unwrap();
    let previous = Document::load_mem(&bytes).unwrap().xref_start;
    let id = source.max_id + 1;
    let mut file = sparse_file::create_sparse_file(input);
    file.write_all(&bytes).unwrap();
    file.write_all(b"\n").unwrap();
    let offset = file.stream_position().unwrap();
    writeln!(file, "{id} 0 obj\n<</Length 537919488>>\nstream").unwrap();
    file.seek(SeekFrom::Current(513 * 1024 * 1024)).unwrap();
    file.write_all(b"\nendstream\nendobj\n").unwrap();
    let xref = file.stream_position().unwrap();
    write!(file, "xref\n{id} 1\n{offset:010} 00000 n \ntrailer\n<</Size {}/Root 1 0 R/Info 12 0 R/ID[<0123456789abcdef0123456789abcdef><fedcba9876543210fedcba9876543210>]/Prev {previous}>>\nstartxref\n{xref}\n%%EOF\n", id + 1).unwrap();
}

#[test]
fn split_pages_rewrites_a_large_form_when_the_field_page_is_left_out() {
    let input = path("large-form-source", "pdf");
    let output = path("large-form-subset", "pdf");
    let instructions = path("large-form-plan", "json");
    write_review_large_source(&input);
    write(&instructions, r#"{"pages":[{"sourcePageIndex":1,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120}}]}]}"#).unwrap();
    run_split_pages(&input, &output, &instructions);
    assert!(output.metadata().unwrap().len() < input.metadata().unwrap().len());
    let pdf = Document::load(&output).unwrap();
    assert_eq!(pdf.get_pages().len(), 1);
    assert!(!pdf.trailer.has(b"Prev"));
    assert!(!pdf.objects.values().any(|o| o.as_dict().is_ok_and(|d| d
        .get(b"V")
        .and_then(Object::as_str)
        .ok()
        == Some(b"value"))));
    for file in [input, output, instructions] {
        remove_file(file).unwrap();
    }
}

#[test]
fn split_pages_assembly_trailer_policy_is_identical_across_the_size_boundary() {
    for large in [false, true] {
        for stamp in [false, true] {
            let input = path("review-trailer-input", "pdf");
            let output = path("review-trailer-output", "pdf");
            let instructions = path("review-trailer-instructions", "json");
            if large {
                write_review_large_source(&input);
            } else {
                review_catalog_source().save(&input).unwrap();
            }
            let mut value = serde_json::json!({"catalog": "assembly", "pages": [{"sourcePageIndex": 0,
                "rotationQuarterTurns": 0, "outputs": [{"cropRect": {"x": 0, "y": 0, "width": 200, "height": 120}}]}]});
            if stamp {
                value["provenanceStampHex"] = "54455354".into();
            }
            write(&instructions, value.to_string()).unwrap();
            let result = requests::run(
                Op::SplitPagesFile,
                &[&input],
                Some(&output),
                0,
                &[],
                &requests::payload(&instructions),
            );
            assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
            let json = Command::new(qpdf_path())
                .args(["--json", "--json-stream-data=none", "--json-key=qpdf"])
                .arg(&output)
                .output()
                .unwrap();
            assert!(
                json.status.success(),
                "{}",
                String::from_utf8_lossy(&json.stderr)
            );
            let json: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
            let objects = &json["qpdf"][1];
            let trailer = &objects["trailer"]["value"];
            assert!(
                trailer["/ID"].is_null(),
                "assembly must not inherit source ID (large={large}, stamp={stamp}): {trailer}"
            );
            if stamp {
                let id = trailer["/Info"].as_str().unwrap();
                let info = &objects[format!("obj:{id}")]["value"];
                assert_eq!(
                    info.as_object().unwrap().len(),
                    1,
                    "assembly Info is stamp-only: {info}"
                );
                assert_eq!(info["/EVBScanCleanup"], "u:54455354");
            } else {
                assert!(
                    trailer["/Info"].is_null(),
                    "unstamped assembly must not inherit source Info: {trailer}"
                );
            }
            let check = Command::new(qpdf_path())
                .arg("--check")
                .arg(&output)
                .output()
                .unwrap();
            assert!(
                check.status.success(),
                "{}",
                String::from_utf8_lossy(&check.stderr)
            );
            for file in [input, output, instructions] {
                let _ = remove_file(file);
            }
        }
    }
}
/// Compact assembly replaces raster pages before the final overlay. Catalog
/// destinations must name those listed pages, including at the byte boundary.
#[test]
fn compact_catalog_follows_raster_replacements_at_every_size() {
    for large in [false, true] {
        for preserved in [false, true] {
            let input = path("compact-catalog-source", "pdf");
            let raster = path("compact-catalog-raster", "pdf");
            let primary = path("compact-catalog-primary", "pdf");
            let assembled = path("compact-catalog-assembled", "pdf");
            let output = path("compact-catalog-output", "pdf");
            let instructions = path("compact-catalog-plan", "json");
            let mut source = review_catalog_source();
            source.catalog_mut().unwrap().set("PageLabels", dictionary! {"Nums" => vec![
                0.into(), dictionary! {"S" => "r"}.into(), 2.into(), dictionary! {"S" => "D"}.into()]});
            let title = source.add_object(Object::string_literal("Nested body"));
            let child = source.add_object(dictionary! {"Title" => title, "Parent" => (10,0), "Dest" => Object::string_literal("third")});
            source
                .get_dictionary_mut((10, 0))
                .unwrap()
                .set("First", child);
            source
                .get_dictionary_mut((10, 0))
                .unwrap()
                .set("Last", child);
            source.get_dictionary_mut((10, 0)).unwrap().set("Count", 1);
            source
                .catalog_mut()
                .unwrap()
                .get_mut(b"Dests")
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("surviving", vec![Object::Reference((5, 0)), "Fit".into()]);
            source.save(&input).unwrap();
            let mut blank = Document::with_version("1.7");
            let pages_id = blank.new_object_id();
            let pages = (0..2).map(|_| blank.add_object(dictionary! {"Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(),0.into(),200.into(),120.into()], "Resources" => dictionary! {}})).collect::<Vec<_>>();
            blank.set_object(pages_id, dictionary! {"Type" => "Pages", "Kids" => pages.iter().copied().map(Object::Reference).collect::<Vec<_>>(), "Count" => 2});
            let catalog = blank.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
            blank.trailer.set("Root", catalog);
            let info = blank
                .add_object(dictionary! {"EVBScanCleanup" => Object::string_literal("54455354")});
            blank.trailer.set("Info", info);
            blank.save(&raster).unwrap();
            if preserved {
                review_split(&mut source, &[2], true, true)
                    .save(&primary)
                    .unwrap();
                let result = Command::new(qpdf_path())
                    .arg(&primary)
                    .args(["--coalesce-contents", "--pages"])
                    .arg(&raster)
                    .args(["1", ".", "1", "--"])
                    .arg(&assembled)
                    .output()
                    .unwrap();
                assert!(
                    matches!(result.status.code(), Some(0 | 3)),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
            } else {
                std::fs::copy(&raster, &assembled).unwrap();
            }
            if large {
                // A sparse unreferenced stream forces the path-backed writer.
                // The active catalog and Info inherit from the previous trailer.
                for file_path in [&input, &assembled] {
                    let mut document = Document::load(file_path).unwrap();
                    let root = document
                        .trailer
                        .get(b"Root")
                        .unwrap()
                        .as_reference()
                        .unwrap();
                    let previous = document.xref_start;
                    let info = document
                        .trailer
                        .get(b"Info")
                        .unwrap()
                        .as_reference()
                        .unwrap();
                    let id = document.new_object_id().0;
                    let mut file = std::fs::OpenOptions::new()
                        .write(true)
                        .open(file_path)
                        .unwrap();
                    let offset = file.seek(SeekFrom::End(0)).unwrap();
                    writeln!(file, "{id} 0 obj\n<</Length 537919488>>\nstream").unwrap();
                    // Extend the stream body before writing its trailer.
                    let end = file.stream_position().unwrap() + 513 * 1024 * 1024;
                    file.set_len(end).unwrap();
                    file.seek(SeekFrom::End(0)).unwrap();
                    file.write_all(b"\nendstream\nendobj\n").unwrap();
                    let xref = file.stream_position().unwrap();
                    write!(file,"xref\n{id} 1\n{offset:010} 00000 n \ntrailer\n<</Size {}/Root {} {} R/Info {} {} R/Prev {previous}>>\nstartxref\n{xref}\n%%EOF\n",id+1,root.0,root.1,info.0,info.1).unwrap();
                }
            }
            write(&instructions, serde_json::json!({"pages": [
                {"sourcePageIndex":0,"outputPageIndex":0,"matrix":[1,0,0,1,0,0],"linkOnly":true,"unmappedGeometry":true},
                {"sourcePageIndex":2,"outputPageIndex":1,"matrix":[1,0,0,1,0,0],"linkOnly":true}
            ]}).to_string()).unwrap();
            let result = requests::run(
                Op::OverlayTextFile,
                &[&assembled, &input],
                Some(&output),
                0,
                &[],
                &requests::payload(&instructions),
            );
            assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
            let result = Command::new(qpdf_path())
                .args([
                    "--json",
                    "--json-stream-data=none",
                    "--json-key=qpdf",
                    "--json-key=pages",
                    "--json-key=outlines",
                ])
                .arg(&output)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(json["pages"].as_array().unwrap().len(), 2);
            assert_eq!(json["pages"][0]["label"]["/S"], "/r");
            assert_eq!(json["pages"][0]["label"]["/St"], 1);
            assert_eq!(json["pages"][1]["label"]["/S"], "/D");
            assert_eq!(json["pages"][1]["label"]["/St"], 1);
            assert_eq!(json["outlines"][0]["title"], "first");
            assert_eq!(json["outlines"][0]["destpageposfrom1"], 1);
            assert_eq!(json["outlines"][0]["kids"][0]["title"], "Nested body");
            assert_eq!(json["outlines"][0]["kids"][0]["destpageposfrom1"], 2);
            assert!(json["outlines"][1]["dest"].is_null());
            let objects = &json["qpdf"][1];
            let root = objects["trailer"]["value"]["/Root"].as_str().unwrap();
            let catalog = &objects[format!("obj:{root}")]["value"];
            assert_eq!(
                catalog["/Dests"]["/surviving"][0],
                json["pages"][1]["object"]
            );
            assert!(catalog["/Dests"]["/legacy"].is_null());
            let dests = &catalog["/Names"]["/Dests"]["/Names"];
            assert_eq!(dests[0], "u:first");
            assert_eq!(dests[1][0], json["pages"][0]["object"]);
            assert_eq!(dests[2], "u:third");
            assert_eq!(dests[3][0], json["pages"][1]["object"]);
            let info = objects["trailer"]["value"]["/Info"].as_str().unwrap();
            assert_eq!(
                objects[format!("obj:{info}")]["value"]["/EVBScanCleanup"],
                "u:54455354"
            );
            let check = Command::new(qpdf_path())
                .arg("--check")
                .arg(&output)
                .output()
                .unwrap();
            assert!(
                check.status.success(),
                "{}",
                String::from_utf8_lossy(&check.stderr)
            );
            for file in [input, raster, primary, assembled, output, instructions] {
                let _ = remove_file(file);
            }
        }
    }
}

fn r8_cross_source() -> Document {
    let mut source = review_catalog_source();
    let root = source.add_object(dictionary! {"Type" => "Annot", "Subtype" => "Text", "P" => (5, 0),
        "Rect" => vec![150.into(), 60.into(), 170.into(), 80.into()], "Contents" => Object::string_literal("remote root")});
    source
        .get_dictionary_mut((5, 0))
        .unwrap()
        .set("Annots", vec![Object::Reference(root)]);
    let reply = source.get_dictionary_mut((21, 0)).unwrap();
    reply.set("IRT", root);
    reply.set("Rect", vec![20.into(), 60.into(), 40.into(), 80.into()]);
    source
}

#[test]
fn r8_cross_page_reply_uses_its_own_crop_geometry() {
    for assembly in [false, true] {
        let input = path("r8-cross-input", "pdf");
        let output = path("r8-cross-output", "pdf");
        let instructions = path("r8-cross-instructions", "json");
        r8_cross_source().save(&input).unwrap();
        write(&instructions, serde_json::json!({"catalog": if assembly {"assembly"} else {"source"}, "pages": [
            {"sourcePageIndex": 0, "rotationQuarterTurns": 0, "outputs": [{"cropRect": {"x": 0, "y": 0, "width": 100, "height": 120}}]},
            {"sourcePageIndex": 2, "rotationQuarterTurns": 0, "outputs": [{"cropRect": {"x": 0, "y": 0, "width": 200, "height": 120}}]}
        ]}).to_string()).unwrap();
        run_split_pages(&input, &output, &instructions);
        let split = Document::load(&output).unwrap();
        let annotations = split_page_annotations(&split, 1);
        let reply = annotations
            .iter()
            .find(|(_, a)| a.get(b"Contents").and_then(Object::as_str).ok() == Some(b"reply"));
        assert!(
            reply.is_some(),
            "the reply lies within its own retained crop"
        );
        let root = split_page_annotations(&split, 2)[0].0;
        assert_eq!(
            reply
                .unwrap()
                .1
                .get(b"IRT")
                .unwrap()
                .as_reference()
                .unwrap(),
            root
        );
        for file in [input, output, instructions] {
            let _ = remove_file(file);
        }
    }
}

#[test]
fn r8_mixed_compact_replies_target_only_listed_final_annotations() {
    for preserved_reply in [true, false] {
        for remove_root in [false, true] {
            if remove_root && !preserved_reply {
                continue;
            }
            let input = path("r8-mixed-input", "pdf");
            let primary = path("r8-mixed-primary", "pdf");
            let raster = path("r8-mixed-raster", "pdf");
            let interleave = path("r8-mixed-interleave", "pdf");
            let output = path("r8-mixed-output", "pdf");
            let instructions = path("r8-mixed-instructions", "json");
            let mut source = r8_cross_source();
            source.save(&input).unwrap();
            review_split(
                &mut source,
                &[if preserved_reply { 0 } else { 2 }],
                true,
                false,
            )
            .save(&primary)
            .unwrap();
            save_single_page_pdf(&raster, Stream::new(Dictionary::new(), b"".to_vec()));
            let result = Command::new(qpdf_path())
                .arg(&primary)
                .args(["--coalesce-contents", "--pages"])
                .args(if preserved_reply {
                    vec![".", "1"]
                } else {
                    vec![]
                })
                .arg(&raster)
                .arg("1")
                .args(if preserved_reply {
                    vec![]
                } else {
                    vec![".", "1"]
                })
                .arg("--")
                .arg(&interleave)
                .output()
                .unwrap();
            assert!(
                matches!(result.status.code(), Some(0 | 3)),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            write(&instructions, serde_json::json!({"pages": [
                {"sourcePageIndex": 0, "outputPageIndex": 0, "matrix": [1,0,0,1,0,0], "linkOnly": preserved_reply},
                {"sourcePageIndex": 2, "outputPageIndex": 1, "matrix": [1,0,0,1,0,0], "linkOnly": !preserved_reply,
                    "filterToOutputPage": remove_root,
                    "sourceRegion": if remove_root {serde_json::json!({"matrix": [1,0,0,1,0,0], "rect": {"x":0,"y":0,"width":100,"height":120}})} else {serde_json::Value::Null}}
            ]}).to_string()).unwrap();
            // A retained raster page may crop away its root annotation.
            let result = requests::run(
                Op::OverlayTextFile,
                &[&interleave, &input],
                Some(&output),
                0,
                &[],
                &requests::payload(&instructions),
            );
            assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
            let split = Document::load(&output).unwrap();
            let annotations = (1..=2)
                .flat_map(|page| split_page_annotations(&split, page))
                .collect::<Vec<_>>();
            let reply = &annotations
                .iter()
                .find(|(_, a)| a.get(b"Contents").and_then(Object::as_str).ok() == Some(b"reply"))
                .unwrap()
                .1;
            if remove_root {
                assert!(!reply.has(b"IRT"));
            } else {
                let root = annotations
                    .iter()
                    .find(|(_, a)| {
                        a.get(b"Contents").and_then(Object::as_str).ok() == Some(b"remote root")
                    })
                    .unwrap()
                    .0;
                assert_eq!(
                    reply.get(b"IRT").ok().and_then(|id| id.as_reference().ok()),
                    Some(root)
                );
            }
            assert!(annotations
                .iter()
                .all(|(_, a)| !a.has(b"EVBSourceAnnotation")));
            for file in [input, primary, raster, interleave, output, instructions] {
                let _ = remove_file(file);
            }
        }
    }
}

#[test]
fn r8_radio_exports_follow_pruned_and_duplicated_widgets() {
    let mut source = review_catalog_source();
    let field = source.new_object_id();
    let mut kids = Vec::new();
    for (index, page) in [(3, 0), (4, 0), (5, 0)].into_iter().enumerate() {
        let name = ["A", "B", "C"][index];
        let widget = source.add_object(dictionary! {"Type" => "Annot", "Subtype" => "Widget", "Parent" => field,
            "P" => page, "Rect" => vec![130.into(), 50.into(), 146.into(), 66.into()], "AS" => name});
        kids.push(Object::Reference(widget));
        source
            .get_dictionary_mut(page)
            .unwrap()
            .set("Annots", vec![Object::Reference(widget)]);
    }
    source.set_object(field, dictionary! {"FT" => "Btn", "T" => Object::string_literal("radio"), "Ff" => 32768,
        "V" => "B", "Kids" => kids, "Opt" => vec![Object::string_literal("Option A"), Object::string_literal("Option B"), Object::string_literal("Option C")]});
    source.catalog_mut().unwrap().set("AcroForm", dictionary! {"Fields" => vec![Object::Reference(field)], "CO" => vec![Object::Reference(field)], "NeedAppearances" => true});
    for order in [&[0, 1, 0, 2][..], &[2, 0][..], &[2, 0, 1][..]] {
        let split = review_split(&mut source, order, false, false);
        r8_assert_radio_exports(&split, order);
        let widget = split_page_annotations(&split, 1)[0].1.clone();
        let field = widget
            .get_deref(b"Parent", &split)
            .unwrap()
            .as_dict()
            .unwrap();
        assert_eq!(
            field.get(b"V").and_then(Object::as_name).ok(),
            order.contains(&1).then_some(b"B".as_slice())
        );
    }
    let input = path("r8-radio-input", "pdf");
    let primary = path("r8-radio-primary", "pdf");
    let raster = path("r8-radio-raster", "pdf");
    let interleave = path("r8-radio-interleave", "pdf");
    let output = path("r8-radio-output", "pdf");
    let instructions = path("r8-radio-instructions", "json");
    source.save(&input).unwrap();
    review_split(&mut source, &[2], true, false)
        .save(&primary)
        .unwrap();
    save_single_page_pdf(&raster, Stream::new(Dictionary::new(), Vec::new()));
    let mut raster_document = Document::load(&raster).unwrap();
    let raster_page = raster_document.get_pages()[&1];
    raster_document
        .get_dictionary_mut(raster_page)
        .unwrap()
        .set("Resources", Dictionary::new());
    raster_document.save(&raster).unwrap();
    let result = Command::new(qpdf_path())
        .arg(&primary)
        .args(["--coalesce-contents", "--pages", ".", "1"])
        .arg(&raster)
        .args(["1", "--"])
        .arg(&interleave)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    write(
        &instructions,
        serde_json::json!({"pages": [
            {"sourcePageIndex":2,"outputPageIndex":0,"matrix":[1,0,0,1,0,0],"linkOnly":true},
            {"sourcePageIndex":0,"outputPageIndex":1,"matrix":[1,0,0,1,0,0]}
        ]})
        .to_string(),
    )
    .unwrap();
    let result = requests::run(
        Op::OverlayTextFile,
        &[&interleave, &input],
        Some(&output),
        0,
        &[],
        &requests::payload(&instructions),
    );
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    r8_assert_radio_exports(&Document::load(&output).unwrap(), &[2, 0]);
    for file in [input, primary, raster, interleave, output, instructions] {
        let _ = remove_file(file);
    }
}

fn r8_assert_radio_exports(split: &Document, order: &[usize]) {
    let form = split
        .catalog()
        .unwrap()
        .get(b"AcroForm")
        .unwrap()
        .as_dict()
        .unwrap();
    let field = form.get(b"Fields").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    let dictionary = split.get_dictionary(field).unwrap();
    let kids = dictionary.get(b"Kids").unwrap().as_array().unwrap();
    let options = dictionary.get(b"Opt").unwrap().as_array().unwrap();
    assert_eq!(options.len(), kids.len());
    for (page, source_index) in order.iter().enumerate() {
        let (id, widget) = &split_page_annotations(split, page as u32 + 1)[0];
        assert_eq!(
            widget.get(b"Parent").unwrap().as_reference().unwrap(),
            field,
            "pure widgets remain direct field children"
        );
        let slot = kids
            .iter()
            .position(|kid| kid.as_reference().unwrap() == *id)
            .unwrap();
        assert_eq!(
            options[slot].as_str().unwrap(),
            [b"Option A", b"Option B", b"Option C"][*source_index]
        );
    }
    assert_eq!(
        form.get(b"CO").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap(),
        field
    );
    assert!(form.get(b"NeedAppearances").unwrap().as_bool().unwrap());
}

#[test]
fn r8_indirect_link_targets_an_active_output_page() {
    let mut source = review_catalog_source();
    let subtype = source.add_object(Object::Name(b"Link".to_vec()));
    source
        .get_dictionary_mut((23, 0))
        .unwrap()
        .set("Subtype", subtype);
    let split = review_split(&mut source, &[2, 0], false, false);
    let link = split_page_annotations(&split, 2)
        .into_iter()
        .find(|(_, a)| {
            split
                .dereference(a.get(b"Subtype").unwrap())
                .unwrap()
                .1
                .as_name()
                .ok()
                == Some(b"Link")
        })
        .unwrap()
        .1;
    let destination = link.get(b"Dest").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    assert!(split.get_pages().values().any(|id| *id == destination));
    assert!(!link.has(b"EVBDestinationPage"));
}

#[test]
fn r8_identity_output_retains_accessibility_structure_and_references() {
    let mut source = review_catalog_source();
    let root = source
        .catalog()
        .unwrap()
        .get(b"StructTreeRoot")
        .unwrap()
        .as_reference()
        .unwrap();
    let element = source.add_object(
        dictionary! {"Type" => "StructElem", "S" => "P", "P" => root, "Pg" => (3, 0),
        "K" => vec![Object::Dictionary(dictionary! {"Type" => "OBJR", "Pg" => (3, 0), "Obj" => (20, 0)}),
            Object::Dictionary(dictionary! {"Type" => "MCR", "Pg" => (3, 0), "Stm" => (6, 0), "MCID" => 0})]},
    );
    source.get_dictionary_mut(root).unwrap().set("K", element);
    let split = review_split(&mut source, &[0, 1, 2], false, false);
    assert!(split.catalog().unwrap().has(b"MarkInfo"));
    let root = split
        .dereference(split.catalog().unwrap().get(b"StructTreeRoot").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let element = split
        .dereference(root.get(b"K").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert_eq!(
        element.get(b"Pg").unwrap().as_reference().unwrap(),
        split.get_pages()[&1]
    );
    let members = element.get(b"K").unwrap().as_array().unwrap();
    let objr = members[0].as_dict().unwrap();
    let mcr = members[1].as_dict().unwrap();
    assert!(
        split
            .get_page_contents(split.get_pages()[&1])
            .contains(&mcr.get(b"Stm").unwrap().as_reference().unwrap()),
        "marked content references the painted stream, not a detached clone"
    );
    assert_eq!(
        objr.get(b"Obj").unwrap().as_reference().unwrap(),
        split_page_annotations(&split, 1)[0].0
    );
    let split_pages = split.get_pages();
    assert!(split
        .get_dictionary(split_pages[&1])
        .unwrap()
        .has(b"StructParents"));
    for page_num in [2u32, 3u32] {
        assert!(!split
            .get_dictionary(split_pages[&page_num])
            .unwrap()
            .has(b"StructParents"));
    }
    for (order, removed) in [(&[0, 1, 2][..], false), (&[2, 0][..], true)] {
        let input = path("r8-tag-result-input", "pdf");
        let output = path("r8-tag-result-output", "pdf");
        let instructions = path("r8-tag-result-instructions", "json");
        source.save(&input).unwrap();
        write(
            &instructions,
            serde_json::json!({"pages": order.iter().map(|index| serde_json::json!({
            "sourcePageIndex": index, "rotationQuarterTurns": 0,
            "outputs": [{"cropRect": {"x":0,"y":0,"width":200,"height":120}}]
        })).collect::<Vec<_>>()} )
            .to_string(),
        )
        .unwrap();
        let result = requests::run(
            Op::SplitPagesFile,
            &[&input],
            Some(&output),
            0,
            &[],
            &requests::payload(&instructions),
        );
        assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
        let result: serde_json::Value = if result.data.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_slice(&result.data).unwrap()
        };
        assert_eq!(
            result["accessibilityTagsRemoved"]
                .as_bool()
                .unwrap_or(false),
            removed
        );
        for file in [input, output, instructions] {
            let _ = remove_file(file);
        }
    }
}

// The review's compact plans use qpdf interleaving and the public CLI, so the
// assertions see the final saved identities rather than an intermediate graph.
fn r9_compact(source: &mut Document, specs: &[(usize, bool, i32, i32)]) -> Document {
    let input = path("r9-source", "pdf");
    let primary = path("r9-primary", "pdf");
    let raster = path("r9-raster", "pdf");
    let interleave = path("r9-interleave", "pdf");
    let output = path("r9-output", "pdf");
    let instructions = path("r9-instructions", "json");
    source.save(&input).unwrap();
    let kept = specs.iter().filter(|spec| spec.1).collect::<Vec<_>>();
    write(&instructions, serde_json::json!({"catalog":"assembly", "pages": kept.iter().map(|spec| serde_json::json!({
        "sourcePageIndex":spec.0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":spec.3,"height":120},
        "contentTransform":{"scale":1,"translateX":spec.2,"translateY":0}}]
    })).collect::<Vec<_>>()}).to_string()).unwrap();
    if !kept.is_empty() {
        run_split_pages(&input, &primary, &instructions);
    }
    save_single_page_pdf(&raster, Stream::new(Dictionary::new(), Vec::new()));
    let mut raster_doc = Document::load(&raster).unwrap();
    let raster_page = raster_doc.get_pages()[&1];
    raster_doc
        .get_dictionary_mut(raster_page)
        .unwrap()
        .set("Resources", Dictionary::new());
    raster_doc.save(&raster).unwrap();
    let mut command = Command::new(qpdf_path());
    command
        .arg(if kept.is_empty() { &raster } else { &primary })
        .args(["--coalesce-contents", "--pages"]);
    let mut preserved = 0;
    for spec in specs {
        if spec.1 {
            preserved += 1;
            command.args([".", &preserved.to_string()]);
        } else {
            command.arg(&raster).arg("1");
        }
    }
    let result = command.arg("--").arg(&interleave).output().unwrap();
    assert!(
        matches!(result.status.code(), Some(0 | 3)),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut assembled = Document::load(&interleave).unwrap();
    for (page, spec) in assembled.get_pages().values().zip(specs) {
        if !spec.1 {
            let page = assembled.get_dictionary_mut(*page).unwrap();
            page.set(
                "MediaBox",
                vec![0.into(), 0.into(), spec.3.into(), 120.into()],
            );
            page.set(
                "CropBox",
                vec![0.into(), 0.into(), spec.3.into(), 120.into()],
            );
        }
    }
    assembled.save(&interleave).unwrap();
    write(&instructions, serde_json::json!({"pages":specs.iter().enumerate().map(|(index,spec)| serde_json::json!({
        "sourcePageIndex":spec.0,"outputPageIndex":index,"matrix":[1,0,0,1,spec.2,0],"linkOnly":spec.1,"filterToOutputPage":true
    })).collect::<Vec<_>>()}).to_string()).unwrap();
    let result = requests::run(
        Op::OverlayTextFile,
        &[&interleave, &input],
        Some(&output),
        0,
        &[],
        &requests::payload(&instructions),
    );
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    let saved = Document::load(&output).unwrap();
    for file in [input, primary, raster, interleave, output, instructions] {
        let _ = remove_file(file);
    }
    saved
}

#[test]
fn r9_compact_links_follow_the_catalog_selection_policy() {
    for kind in [0, 1, 2, 3] {
        for coordinate in [None, Some(160), Some(250)] {
            let mut source = review_catalog_source();
            for page in [(3, 0), (4, 0), (5, 0)] {
                source
                    .get_dictionary_mut(page)
                    .unwrap()
                    .set("Annots", Vec::<Object>::new());
            }
            source.catalog_mut().unwrap().remove(b"AcroForm");
            let dest = if let Some(x) = coordinate {
                vec![(3, 0).into(), "XYZ".into(), x.into(), 80.into(), 0.into()]
            } else {
                vec![(3, 0).into(), "Fit".into()]
            };
            let link = source
                .add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Link","P"=>(5,0),
                "Rect"=>vec![20.into(),20.into(),50.into(),40.into()],"Dest"=>dest.clone()});
            source
                .get_dictionary_mut((5, 0))
                .unwrap()
                .set("Annots", vec![Object::Reference(link)]);
            source.catalog_mut().unwrap().set("Names", dictionary! {"Dests"=>dictionary! {"Names"=>vec![Object::string_literal("target"),Object::Array(dest)]}});
            let specs = if kind == 3 {
                vec![(2, true, 0, 200), (0, true, 0, 200), (0, true, 0, 200)]
            } else {
                vec![
                    (2, kind != 2, 0, 200),
                    (0, kind == 0, 0, 100),
                    (0, kind != 2, -100, 100),
                ]
            };
            let saved = r9_compact(&mut source, &specs);
            let annotations = split_page_annotations(&saved, 1);
            let link = &annotations[0].1;
            if coordinate == Some(250) {
                assert!(!link.has(b"Dest"));
            } else {
                let dest = link.get(b"Dest").unwrap().as_array().unwrap();
                let page = if coordinate.is_some() && kind != 3 {
                    3
                } else {
                    2
                };
                assert_eq!(dest[0].as_reference().unwrap(), saved.get_pages()[&page]);
                if coordinate.is_some() {
                    assert_eq!(
                        dest[2].as_float().unwrap(),
                        if kind == 3 { 160.0 } else { 60.0 }
                    );
                }
                let names = saved
                    .catalog()
                    .unwrap()
                    .get(b"Names")
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get(b"Dests")
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get(b"Names")
                    .unwrap()
                    .as_array()
                    .unwrap();
                assert_eq!(&names[1], &Object::Array(dest.clone()));
            }
            assert!(!link.has(b"EVBDestinationPage"));
        }
    }
}

#[test]
fn r9_indirect_raster_widgets_keep_their_final_field_parents() {
    for indirect in [false, true] {
        let mut source = review_catalog_source();
        let fields = [source.new_object_id(), source.new_object_id()];
        let subtype = if indirect {
            Object::Reference(source.add_object(Object::Name(b"Widget".to_vec())))
        } else {
            "Widget".into()
        };
        let mut kids = [Vec::new(), Vec::new()];
        for (index, page) in [(3, 0), (4, 0), (5, 0)].into_iter().enumerate() {
            let mut annots = Vec::new();
            for (n, field) in fields.iter().enumerate() {
                let widget = source.add_object(dictionary! {"Type"=>"Annot","Subtype"=>subtype.clone(),"P"=>page,"Parent"=>*field,
                    "Rect"=>vec![20.into(),20.into(),40.into(),40.into()],"AS"=>["A","B","C"][index]});
                kids[n].push(Object::Reference(widget));
                annots.push(Object::Reference(widget));
            }
            source
                .get_dictionary_mut(page)
                .unwrap()
                .set("Annots", annots);
        }
        source.set_object(fields[0],dictionary! {"FT"=>"Btn","T"=>Object::string_literal("radio"),"Ff"=>32768,"Kids"=>kids[0].clone(),
            "Opt"=>vec![Object::string_literal("Option A"),Object::string_literal("Option B"),Object::string_literal("Option C")]});
        source.set_object(
            fields[1],
            dictionary! {"FT"=>"Tx","T"=>Object::string_literal("text"),"Kids"=>kids[1].clone()},
        );
        source.catalog_mut().unwrap().set("AcroForm",dictionary! {"Fields"=>fields.iter().copied().map(Object::Reference).collect::<Vec<_>>()});
        let saved = r9_compact(&mut source, &[(2, true, 0, 200), (0, false, 0, 200)]);
        let form = saved
            .catalog()
            .unwrap()
            .get(b"AcroForm")
            .unwrap()
            .as_dict()
            .unwrap();
        let fields = form.get(b"Fields").unwrap().as_array().unwrap();
        for page in 1..=2 {
            let annotations = split_page_annotations(&saved, page);
            assert_eq!(annotations.len(), 2);
            for (id, widget) in annotations {
                let parent = widget.get(b"Parent").unwrap().as_reference().unwrap();
                assert!(fields.contains(&Object::Reference(parent)));
                let kids = saved
                    .get_dictionary(parent)
                    .unwrap()
                    .get(b"Kids")
                    .unwrap()
                    .as_array()
                    .unwrap();
                assert!(kids.contains(&Object::Reference(id)));
            }
        }
    }
}

#[test]
fn r9_identity_tags_drop_when_an_objr_annotation_is_cropped_away() {
    let mut source = review_catalog_source();
    for page in [(3, 0), (4, 0), (5, 0)] {
        source
            .get_dictionary_mut(page)
            .unwrap()
            .set("Annots", Vec::<Object>::new());
    }
    source.catalog_mut().unwrap().remove(b"AcroForm");
    let root = source
        .catalog()
        .unwrap()
        .get(b"StructTreeRoot")
        .unwrap()
        .as_reference()
        .unwrap();
    let note = source.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Text","P"=>(3,0),"StructParent"=>10,
        "Rect"=>vec![150.into(),60.into(),170.into(),80.into()],"Contents"=>Object::string_literal("outside crop note")});
    let kept = source.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Text","P"=>(3,0),"StructParent"=>11,
        "Rect"=>vec![20.into(),60.into(),40.into(),80.into()],"Contents"=>Object::string_literal("inside crop note")});
    let element = source.add_object(
        dictionary! {"Type"=>"StructElem","S"=>"Annot","P"=>root,"Pg"=>(3,0),
        "K"=>dictionary! {"Type"=>"OBJR","Pg"=>(3,0),"Obj"=>note}},
    );
    let tree = source.add_object(dictionary! {"Nums"=>vec![10.into(),element.into()]});
    source.get_dictionary_mut(root).unwrap().set("K", element);
    source
        .get_dictionary_mut(root)
        .unwrap()
        .set("ParentTree", tree);
    source
        .get_dictionary_mut((3, 0))
        .unwrap()
        .set("CropBox", vec![0.into(), 0.into(), 100.into(), 120.into()]);
    source.get_dictionary_mut((3, 0)).unwrap().set(
        "Annots",
        vec![Object::Reference(note), Object::Reference(kept)],
    );
    let input = path("r9-tags-input", "pdf");
    let output = path("r9-tags-output", "pdf");
    let instructions = path("r9-tags-plan", "json");
    source.save(&input).unwrap();
    write(&instructions,serde_json::json!({"pages":(0..3).map(|index|serde_json::json!({"sourcePageIndex":index,"rotationQuarterTurns":0,
        "outputs":[{"cropRect":{"x":0,"y":0,"width":if index==0 {100} else {200},"height":120}}]})).collect::<Vec<_>>()} ).to_string()).unwrap();
    let result = run_split_pages_output(&input, &output, &instructions);
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    let saved = Document::load(&output).unwrap();
    assert!(!saved.catalog().unwrap().has(b"StructTreeRoot"));
    assert!(!saved.catalog().unwrap().has(b"MarkInfo"));
    for page in saved.get_pages().values() {
        assert!(!saved.get_dictionary(*page).unwrap().has(b"StructParents"));
    }
    let annotations = split_page_annotations(&saved, 1);
    assert_eq!(annotations.len(), 1);
    assert!(!annotations[0].1.has(b"StructParent"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&result.data).unwrap()
            ["accessibilityTagsRemoved"],
        true
    );
    for file in [input, output, instructions] {
        let _ = remove_file(file);
    }
}

/// Runs a page-structure command with its pages written to a pages file.
fn page_structure(operation: Op, input: &Path, pages: &str, output: &Path) -> Reply {
    requests::run(
        operation,
        &[input],
        Some(output),
        0,
        &requests::parse_pages(pages),
        b"",
    )
}

#[test]
fn tagged_subset_preserves_selected_structure_for_saved_and_printed_outputs() {
    let input = path("tagged-print-subset", "pdf");
    let saved = path("tagged-saved-subset", "pdf");
    let fixture = include_bytes!("../../../../tests/fixtures/electron/pdf-preservation/tagged.pdf");
    let first_page_content = {
        let source = Document::load_mem(fixture).unwrap();
        source.get_page_content(source.get_pages()[&1])
    };
    // An extracted copy and an in-place edit keep the same structure.
    for destination in [&saved, &input] {
        std::fs::write(&input, fixture).unwrap();
        let accepted = page_structure(Op::ExtractPages, &input, "1", destination);
        assert!(
            accepted.is_ok(),
            "{}",
            String::from_utf8_lossy(&accepted.error)
        );
        let output = Document::load(destination).unwrap();
        assert_eq!(output.get_pages().len(), 1);
        let root = output
            .dereference(output.catalog().unwrap().get(b"StructTreeRoot").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let kids = root.get(b"K").unwrap().as_array().unwrap();
        assert_eq!(kids.len(), 1);
        let paragraph = output.dereference(&kids[0]).unwrap().1.as_dict().unwrap();
        assert_eq!(
            paragraph.get(b"ActualText").unwrap().as_str().unwrap(),
            b"ORIGINAL-1"
        );
        assert_eq!(
            paragraph.get(b"Pg").unwrap().as_reference().unwrap(),
            output.get_pages()[&1]
        );
        let parents = output
            .dereference(root.get(b"ParentTree").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        assert_eq!(parents.get(b"Nums").unwrap().as_array().unwrap().len(), 2);
        assert_eq!(
            output.get_page_content(output.get_pages()[&1]),
            first_page_content
        );
        let check = Command::new(qpdf_path())
            .arg("--check")
            .arg(destination)
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
    }
    // A refused edit leaves an existing destination as it was.
    std::fs::write(&input, fixture).unwrap();
    let before = std::fs::read(&saved).unwrap();
    assert!(!page_structure(Op::DeletePages, &input, "1-2", &saved).is_ok());
    assert_eq!(std::fs::read(&saved).unwrap(), before);
    for structure in [Object::Null, Object::Reference((999_999, 0))] {
        let mut damaged = Document::load_mem(fixture).unwrap();
        damaged
            .catalog_mut()
            .unwrap()
            .set("StructTreeRoot", structure);
        damaged.save(&input).unwrap();
        let accepted = page_structure(Op::ReorderPages, &input, "1-2", &saved);
        assert!(
            accepted.is_ok(),
            "{}",
            String::from_utf8_lossy(&accepted.error)
        );
        let output = Document::load(&saved).unwrap();
        assert_eq!(output.get_pages().len(), 2);
        assert!(!output.catalog().unwrap().has(b"StructTreeRoot"));
        let check = Command::new(qpdf_path())
            .arg("--check")
            .arg(&saved)
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
    }
    // A tagged source with a form must retain the selected page's widget in
    // the repaired field graph, not merely pass the tag policy.
    let mut form_source = review_catalog_source();
    let page = form_source
        .get_pages()
        .keys()
        .copied()
        .find(|page| {
            split_page_annotations(&form_source, *page)
                .iter()
                .any(|(_, annotation)| {
                    annotation.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Widget")
                })
        })
        .unwrap();
    // Its widget names a structure parent the untagged document lacks; the
    // reconciled widget must not be replaced by the stale source copy.
    let source_widget = split_page_annotations(&form_source, page)
        .into_iter()
        .find(|(_, annotation)| {
            annotation.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Widget")
        })
        .unwrap()
        .0;
    form_source
        .get_dictionary_mut(source_widget)
        .unwrap()
        .set("StructParent", 7);
    form_source.save(&input).unwrap();
    let accepted = page_structure(Op::ExtractPages, &input, &page.to_string(), &input);
    assert!(
        accepted.is_ok(),
        "{}",
        String::from_utf8_lossy(&accepted.error)
    );
    let result = Document::load(&input).unwrap();
    let widget = split_page_annotations(&result, 1)
        .into_iter()
        .find(|(_, annotation)| {
            annotation.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Widget")
        })
        .unwrap()
        .0;
    let form = result
        .dereference(result.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert_eq!(
        form.get(b"Fields").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap(),
        widget
    );
    assert!(!result.get_dictionary(widget).unwrap().has(b"StructParent"));
    for file in [&input, &saved] {
        let _ = remove_file(file);
    }
}

#[test]
fn subset_keeps_an_annotation_struct_parent_only_for_the_annotation_its_element_marks() {
    let input = path("struct-parent-collision", "pdf");
    let output = path("struct-parent-collision-out", "pdf");
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let page = document.new_object_id();
    let marked = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link", "StructParent" => 1, "P" => page,
        "Rect" => vec![10.into(), 10.into(), 50.into(), 30.into()],
    });
    // Imported from another source, this link reuses the same ParentTree key.
    let colliding = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link", "StructParent" => 1, "P" => page,
        "Rect" => vec![60.into(), 10.into(), 90.into(), 30.into()],
    });
    let element = document.add_object(dictionary! {
        "Type" => "StructElem", "S" => "Link", "Pg" => page,
        "K" => dictionary! {"Type" => "OBJR", "Obj" => marked, "Pg" => page},
    });
    let content = document.add_object(Stream::new(dictionary! {}, b"q Q".to_vec()));
    document.objects.insert(
        page,
        Object::Dictionary(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Annots" => vec![marked.into(), colliding.into()],
        }),
    );
    document.objects.insert(
        pages,
        Object::Dictionary(
            dictionary! {"Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1},
        ),
    );
    let root = document.add_object(dictionary! {
        "Type" => "StructTreeRoot", "K" => vec![element.into()],
        "ParentTree" => dictionary! {"Nums" => vec![1.into(), element.into()]},
    });
    let catalog = document.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages, "StructTreeRoot" => root,
        "MarkInfo" => dictionary! {"Marked" => true},
    });
    document.trailer.set("Root", catalog);
    document.save(&input).unwrap();

    let result = page_structure(Op::ExtractPages, &input, "1", &output);
    assert!(result.is_ok(), "{}", String::from_utf8_lossy(&result.error));
    let saved = Document::load(&output).unwrap();
    assert!(saved.catalog().unwrap().has(b"StructTreeRoot"));
    // The output renumbers objects; the page lists the marked link first.
    let struct_parents = split_page_annotations(&saved, 1)
        .into_iter()
        .map(|(_, annotation)| {
            annotation
                .get(b"StructParent")
                .and_then(Object::as_i64)
                .ok()
        })
        .collect::<Vec<_>>();
    assert_eq!(struct_parents, [Some(1), None]);
    for file in [input, output] {
        let _ = remove_file(file);
    }
}

/// Two 200x120 pages, a structure tree whose element marks page 2, and an
/// outline of `titles`, each item naming its page by /Dest and the element by
/// /SE, as Acrobat writes a tagged document's bookmarks. Returns the source,
/// its pages, the outline items in order and the structure element.
fn tagged_outline_source(
    titles: &[&str],
) -> (
    Document,
    [lopdf::ObjectId; 2],
    Vec<lopdf::ObjectId>,
    lopdf::ObjectId,
) {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let pages = [0, 1].map(|_| {
        let content = document.add_object(Stream::new(dictionary! {}, Vec::new()));
        document.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "StructParents" => 0,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 120.into()],
            "Resources" => Dictionary::new(), "Contents" => content,
        })
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages", "Count" => 2,
            "Kids" => pages.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
        }
        .into(),
    );
    let tree_id = document.new_object_id();
    let element = document.add_object(dictionary! {
        "Type" => "StructElem", "S" => "P", "P" => tree_id, "Pg" => pages[1],
    });
    document.objects.insert(
        tree_id,
        dictionary! {"Type" => "StructTreeRoot", "K" => vec![Object::Reference(element)]}.into(),
    );
    let outlines_id = document.new_object_id();
    let items = titles
        .iter()
        .map(|_| document.new_object_id())
        .collect::<Vec<_>>();
    for (index, (title, id)) in titles.iter().zip(&items).enumerate() {
        let mut item = dictionary! {
            "Title" => Object::string_literal(*title), "Parent" => outlines_id,
            "Dest" => vec![Object::Reference(pages[index % 2]), "Fit".into()],
            "SE" => element,
        };
        if index > 0 {
            item.set("Prev", items[index - 1]);
        }
        if let Some(next) = items.get(index + 1) {
            item.set("Next", *next);
        }
        document.objects.insert(*id, item.into());
    }
    document.objects.insert(
        outlines_id,
        dictionary! {
            "Type" => "Outlines", "Count" => titles.len() as i64,
            "First" => items[0], "Last" => *items.last().unwrap(),
        }
        .into(),
    );
    let catalog = document.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages_id, "Outlines" => outlines_id,
        "StructTreeRoot" => tree_id, "MarkInfo" => dictionary! {"Marked" => true},
    });
    document.trailer.set("Root", catalog);
    (document, pages, items, element)
}

/// Every dictionary the document writes, streams' included.
fn written_dictionaries(document: &Document) -> Vec<&Dictionary> {
    document
        .objects
        .values()
        .filter_map(|object| match object {
            Object::Dictionary(dictionary) => Some(dictionary),
            Object::Stream(stream) => Some(&stream.dict),
            _ => None,
        })
        .collect()
}

fn count_typed(document: &Document, kind: &[u8]) -> usize {
    written_dictionaries(document)
        .into_iter()
        .filter(|dictionary| dictionary.get(b"Type").and_then(Object::as_name).ok() == Some(kind))
        .count()
}

fn count_key(document: &Document, key: &[u8]) -> usize {
    written_dictionaries(document)
        .into_iter()
        .filter(|dictionary| dictionary.has(key))
        .count()
}

/// The outline items, in order, as each title and the output page number its
/// destination or GoTo action names.
fn outline_items(document: &Document) -> Vec<(String, Option<u32>, Dictionary)> {
    let pages = document
        .get_pages()
        .into_iter()
        .map(|(number, id)| (id, number))
        .collect::<std::collections::HashMap<_, _>>();
    let outlines = document
        .dereference(document.catalog().unwrap().get(b"Outlines").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let mut items = Vec::new();
    let mut next = outlines.get(b"First").ok().cloned();
    while let Some(reference) = next {
        let item = document
            .dereference(&reference)
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let destination = item.get(b"Dest").ok().or_else(|| {
            let action = document.dereference(item.get(b"A").ok()?).ok()?.1;
            action.as_dict().ok()?.get(b"D").ok()
        });
        let page = destination
            .and_then(|destination| document.dereference(destination).ok())
            .and_then(|(_, destination)| destination.as_array().ok()?.first()?.as_reference().ok())
            .and_then(|page| pages.get(&page).copied());
        let title = item.get(b"Title").unwrap().as_str().unwrap();
        items.push((
            String::from_utf8(title.to_vec()).unwrap(),
            page,
            item.clone(),
        ));
        next = item.get(b"Next").ok().cloned();
    }
    items
}

#[test]
fn outline_structure_elements_never_carry_dropped_pages_into_a_split_or_assembly() {
    let titles = ["one", "two", "three"];
    let (mut source, _, _, _) = tagged_outline_source(&titles);

    // Acrobat's /SE reaches page 2 through the element's /Pg. A one-page split
    // writes neither, and the outline still holds every heading.
    let split = review_split(&mut source, &[0], false, false);
    assert_eq!(count_key(&split, b"SE"), 0);
    assert_eq!(count_typed(&split, b"Page"), 1);
    assert_eq!(count_typed(&split, b"StructElem"), 0);
    let items = outline_items(&split);
    assert_eq!(
        items
            .iter()
            .map(|(title, page, _)| (title.as_str(), *page))
            .collect::<Vec<_>>(),
        [("one", Some(1)), ("two", None), ("three", Some(1))]
    );

    // Clean Up's final pass restores the outline over a preserved and a
    // rasterized page, in reverse order.
    let assembled = r9_compact(&mut source, &[(1, true, 0, 200), (0, false, 0, 200)]);
    assert_eq!(count_key(&assembled, b"SE"), 0);
    assert_eq!(
        outline_items(&assembled)
            .iter()
            .map(|(title, page, _)| (title.as_str(), *page))
            .collect::<Vec<_>>(),
        [("one", Some(2)), ("two", Some(1)), ("three", Some(2))]
    );
}

#[test]
fn outline_goto_actions_drop_their_structure_destination() {
    let (mut source, pages, items, element) = tagged_outline_source(&["one", "two"]);
    let item = source.get_dictionary_mut(items[0]).unwrap();
    item.remove(b"Dest");
    item.set(
        "A",
        dictionary! {
            "S" => "GoTo",
            "D" => vec![Object::Reference(pages[0]), "Fit".into()],
            "SD" => vec![Object::Reference(element), "Fit".into()],
        },
    );

    let split = review_split(&mut source, &[0], false, false);
    let assembled = r9_compact(&mut source, &[(1, true, 0, 200), (0, false, 0, 200)]);
    for (output, page) in [(&split, 1), (&assembled, 2)] {
        let (title, destination, item) = &outline_items(output)[0];
        assert_eq!((title.as_str(), *destination), ("one", Some(page)));
        let action = output.dereference(item.get(b"A").unwrap()).unwrap().1;
        assert!(!action.as_dict().unwrap().has(b"SD"));
        assert_eq!(count_typed(output, b"StructElem"), 0);
    }
}

#[test]
fn outline_chained_next_goto_actions_drop_structure_destinations() {
    let (mut source, pages, items, element) = tagged_outline_source(&["one", "two"]);
    let chained = source.add_object(dictionary! {
        "S" => "GoTo",
        "D" => vec![Object::Reference(pages[1]), "Fit".into()],
        "SD" => vec![Object::Reference(element), "Fit".into()],
    });
    let item0 = source.get_dictionary_mut(items[0]).unwrap();
    item0.remove(b"Dest");
    item0.set(
        "A",
        dictionary! {
            "S" => "GoTo",
            "D" => vec![Object::Reference(pages[0]), "Fit".into()],
            "Next" => Object::Reference(chained),
        },
    );
    let item1 = source.get_dictionary_mut(items[1]).unwrap();
    item1.remove(b"Dest");
    // Two /Next branches sharing the same indirect action object form a DAG,
    // not a cycle, and must both remap cleanly.
    item1.set(
        "A",
        dictionary! {
            "S" => "URI",
            "URI" => Object::string_literal("https://example.invalid"),
            "Next" => vec![Object::Reference(chained), Object::Null, Object::Reference(chained)],
        },
    );

    let split = review_split(&mut source, &[0], false, false);
    assert_eq!(count_typed(&split, b"Page"), 1);
    assert_eq!(count_key(&split, b"SD"), 0);
    assert_eq!(count_typed(&split, b"StructElem"), 0);
    let (_, _, split_first) = &outline_items(&split)[0];
    assert!(!split_first
        .get(b"A")
        .unwrap()
        .as_dict()
        .unwrap()
        .has(b"Next"));

    let assembled = r9_compact(&mut source, &[(1, true, 0, 200), (0, false, 0, 200)]);
    assert_eq!(count_key(&assembled, b"SD"), 0);
    assert_eq!(count_typed(&assembled, b"StructElem"), 0);
    let assembled_items = outline_items(&assembled);
    assert_eq!(assembled_items[0].1, Some(2));
    let next_action = assembled
        .dereference(
            assembled_items[0]
                .2
                .get(b"A")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"Next")
                .unwrap(),
        )
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert!(!next_action.has(b"SD"));
    assert_eq!(
        next_action.get(b"D").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap(),
        assembled.get_pages()[&1]
    );
}

#[test]
fn outline_links_to_nodes_outside_the_walked_outline_are_dropped() {
    let (mut source, pages, items, _) = tagged_outline_source(&["one", "two"]);
    let stray = source.add_object(dictionary! {
        "Title" => Object::string_literal("stray"), "Dest" => vec![Object::Reference(pages[1]), "Fit".into()],
    });
    source
        .get_dictionary_mut(items[0])
        .unwrap()
        .set("Last", stray);
    source
        .get_dictionary_mut(items[0])
        .unwrap()
        .set("Prev", stray);

    let split = review_split(&mut source, &[0, 1], false, false);
    let (_, _, first) = &outline_items(&split)[0];
    assert!(!first.has(b"Last") && !first.has(b"Prev"));
    assert!(written_dictionaries(&split)
        .iter()
        .all(
            |dictionary| dictionary.get(b"Title").and_then(Object::as_str).ok() != Some(b"stray")
        ));
    let (_, _, second) = &outline_items(&split)[1];
    assert!(second.has(b"Prev") && second.has(b"Parent"));
}

#[test]
fn assembly_keeps_a_hundred_sibling_bookmarks() {
    let titles = (0..100)
        .map(|index| format!("item {index}"))
        .collect::<Vec<_>>();
    let (mut source, _, _, _) =
        tagged_outline_source(&titles.iter().map(String::as_str).collect::<Vec<_>>());
    let assembled = r9_compact(&mut source, &[(0, true, 0, 200), (1, false, 0, 200)]);
    let items = outline_items(&assembled);
    assert_eq!(
        items
            .iter()
            .map(|(title, _, _)| title.clone())
            .collect::<Vec<_>>(),
        titles
    );
    assert!(items
        .iter()
        .enumerate()
        .all(|(index, (_, page, _))| *page == Some(index as u32 % 2 + 1)));
}

#[test]
fn split_pages_clips_blank_pages_with_direct_and_indirect_null_contents() {
    let input = path("split-null-contents-input", "pdf");
    let output = path("split-null-contents-output", "pdf");
    let instructions = path("split-null-contents-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let null_contents_id = document.add_object(Object::Null);
    let direct_null_page = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Contents" => Object::Null,
    });
    let indirect_null_page = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Contents" => Object::Reference(null_contents_id),
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![
                Object::Reference(direct_null_page),
                Object::Reference(indirect_null_page),
            ],
            "Count" => 2,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(
        &instructions,
        r#"{"pages":[
            {"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":7.5,"y":0,"width":100,"height":100},"sourceClipRect":{"x":20,"y":0,"width":75,"height":100}}]},
            {"sourcePageIndex":1,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":7.5,"y":0,"width":100,"height":100},"sourceClipRect":{"x":20,"y":0,"width":75,"height":100}}]}
        ]}"#,
    )
    .unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let pages = split.get_pages();
    assert_eq!(pages.len(), 2);
    for page_number in [1_u32, 2] {
        let page = split.get_dictionary(pages[&page_number]).unwrap();
        let streams = page.get(b"Contents").unwrap().as_array().unwrap();
        assert_eq!(streams.len(), 2);
        let prefix = split
            .get_object(streams[0].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .clone();
        let suffix = split
            .get_object(streams[1].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .clone();
        assert_eq!(prefix, b"q 20 0 75 100 re\nW\nn\n".to_vec());
        assert_eq!(suffix, b"\nQ\n".to_vec());
    }

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

#[test]
fn split_pages_reports_source_clip_rect_errors_by_field_name() {
    let input = path("split-bad-source-clip-input", "pdf");
    let output = path("split-bad-source-clip-output", "pdf");
    let instructions = path("split-bad-source-clip-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(
        &instructions,
        r#"{"pages":[
            {"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[
                {"cropRect":{"x":0,"y":0,"width":200,"height":100},"sourceClipRect":{"x":0,"y":0,"width":0,"height":100}}
            ]}
        ]}"#,
    )
    .unwrap();

    let result = run_split_pages_output(&input, &output, &instructions);
    assert!(!result.is_ok());
    let stderr = String::from_utf8_lossy(&result.error);
    assert!(
        stderr.contains("sourceClipRect"),
        "expected sourceClipRect in error: {stderr}"
    );
    assert!(
        !stderr.contains("cropRect"),
        "error should not blame cropRect: {stderr}"
    );

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

#[test]
fn split_pages_keeps_notes_in_overlapping_source_clips_on_one_output() {
    let input = path("split-overlap-clip-notes-input", "pdf");
    let output = path("split-overlap-clip-notes-output", "pdf");
    let instructions = path("split-overlap-clip-notes-instructions", "json");
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let note_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => vec![96.into(), 46.into(), 104.into(), 54.into()],
        "Contents" => Object::string_literal("overlap note"),
    });
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Annots" => vec![Object::Reference(note_id)],
    });
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();
    write(
        &instructions,
        r#"{"pages":[
            {"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[
                {"cropRect":{"x":0,"y":0,"width":120,"height":100},"sourceClipRect":{"x":0,"y":0,"width":110,"height":100}},
                {"cropRect":{"x":80,"y":0,"width":120,"height":100},"sourceClipRect":{"x":90,"y":0,"width":110,"height":100}}
            ]}
        ]}"#,
    )
    .unwrap();

    run_split_pages(&input, &output, &instructions);

    let split = Document::load(&output).unwrap();
    let pages = split.get_pages();
    assert_eq!(pages.len(), 2);
    let page_notes = |page_number: u32| -> Vec<String> {
        let page = split.get_dictionary(pages[&page_number]).unwrap();
        let Ok(annots) = page.get(b"Annots").and_then(Object::as_array) else {
            return Vec::new();
        };
        annots
            .iter()
            .filter_map(|item| item.as_reference().ok())
            .filter_map(|id| split.get_dictionary(id).ok())
            .filter_map(|dict| dict.get(b"Contents").and_then(Object::as_str).ok())
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .collect()
    };
    assert_eq!(page_notes(1), vec!["overlap note"]);
    assert!(page_notes(2).is_empty());

    let _ = remove_file(input);
    let _ = remove_file(output);
    let _ = remove_file(instructions);
}

#[test]
fn cleanup_keeps_attached_file_and_catalog_association() {
    let mut source = review_catalog_source();
    let mut stream = Stream::new(dictionary! {"Type"=>"EmbeddedFile"}, vec![42; 4096]);
    stream.compress().unwrap();
    let encoded = stream.content.clone();
    let data = source.add_object(stream);
    let file = source.add_object(dictionary! {
        "Type"=>"Filespec", "F"=>Object::string_literal("notes.bin"), "EF"=>dictionary!{"F"=>data},
    });
    let names = source
        .catalog()
        .unwrap()
        .get(b"Names")
        .unwrap()
        .as_reference()
        .unwrap();
    source.get_dictionary_mut(names).unwrap().set(
        "EmbeddedFiles",
        dictionary! {
            "Names"=>vec![Object::string_literal("notes.bin"), Object::Reference(file)],
        },
    );
    source
        .catalog_mut()
        .unwrap()
        .set("AF", vec![Object::Reference(file)]);
    let saved = r9_compact(&mut source, &[(0, false, 0, 200)]);
    let catalog = saved.catalog().unwrap();
    let names = catalog
        .get_deref(b"Names", &saved)
        .unwrap()
        .as_dict()
        .unwrap();
    let tree = names
        .get_deref(b"EmbeddedFiles", &saved)
        .unwrap()
        .as_dict()
        .unwrap();
    let entries = tree
        .get_deref(b"Names", &saved)
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(entries[0].as_str().unwrap(), b"notes.bin");
    assert_eq!(
        catalog
            .get_deref(b"AF", &saved)
            .unwrap()
            .as_array()
            .unwrap()[0],
        entries[1]
    );
    let file = saved.dereference(&entries[1]).unwrap().1.as_dict().unwrap();
    let ef = file.get_deref(b"EF", &saved).unwrap().as_dict().unwrap();
    let payload = ef.get_deref(b"F", &saved).unwrap().as_stream().unwrap();
    assert_eq!(payload.content, encoded);
}

#[test]
fn cleanup_keeps_page_only_association_on_first_output() {
    let mut source = review_catalog_source();
    let data = source.add_object(Stream::new(
        dictionary! {"Type"=>"EmbeddedFile"},
        b"sheet".to_vec(),
    ));
    let file = source.add_object(dictionary! {"Type"=>"Filespec", "F"=>Object::string_literal("sheet.xml"), "EF"=>dictionary!{"F"=>data}});
    source
        .get_dictionary_mut((3, 0))
        .unwrap()
        .set("AF", vec![Object::Reference(file)]);
    let saved = r9_compact(&mut source, &[(0, false, 0, 100), (0, false, -100, 100)]);
    let page = saved.get_dictionary(saved.get_pages()[&1]).unwrap();
    let files = page.get_deref(b"AF", &saved).unwrap().as_array().unwrap();
    let spec = saved.dereference(&files[0]).unwrap().1.as_dict().unwrap();
    assert_eq!(spec.get(b"F").unwrap().as_str().unwrap(), b"sheet.xml");
    assert!(!saved
        .get_dictionary(saved.get_pages()[&2])
        .unwrap()
        .has(b"AF"));
}

#[test]
fn split_pages_rewrites_a_large_form_when_only_the_right_leaf_is_removed() {
    let input = path("large-leaf-source", "pdf");
    let output = path("large-leaf-kept", "pdf");
    let instructions = path("large-leaf-plan", "json");
    write_review_large_source(&input);
    let mut pages = Vec::new();
    for index in 0..3 {
        let rect =
            serde_json::json!({"x":0,"y":0,"width":if index==0 {100} else {200},"height":120});
        pages.push(
            serde_json::json!({"sourcePageIndex":index, "rotationQuarterTurns":0,
            "keptRegion":{"matrix":[1,0,0,1,0,0],"rect":rect}, "outputs":[{"cropRect":rect}]}),
        );
    }
    write(
        &instructions,
        serde_json::json!({"pages":pages}).to_string(),
    )
    .unwrap();
    run_split_pages(&input, &output, &instructions);
    assert!(output.metadata().unwrap().len() < input.metadata().unwrap().len());
    let pdf = Document::load(&output).unwrap();
    assert_eq!(pdf.get_pages().len(), 3);
    assert!(!pdf.trailer.has(b"Prev"));
    assert!(!pdf.objects.values().any(|o| o.as_dict().is_ok_and(|d| d
        .get(b"V")
        .and_then(Object::as_str)
        .ok()
        == Some(b"value"))));
    for file in [input, output, instructions] {
        remove_file(file).unwrap();
    }
}

#[test]
fn split_pages_purges_detached_answer_from_large_output_bytes() {
    let input = path("detached-input", "pdf");
    let output = path("detached-output", "pdf");
    let plan = path("detached-plan", "json");
    let mut source = review_catalog_source();
    source.catalog_mut().unwrap().remove(b"AcroForm");
    let answer = b"detached-secret-answer";
    source
        .get_dictionary_mut((27, 0))
        .unwrap()
        .set("V", Object::string_literal(answer.to_vec()));
    write_large_form(&input, source);
    write(&plan, r#"{"pages":[{"sourcePageIndex":1,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":120}}]}]}"#).unwrap();
    run_split_pages(&input, &output, &plan);
    let bytes = std::fs::read(&output).unwrap();
    assert!(!bytes.windows(answer.len()).any(|w| w == answer));
    assert!(!Document::load_mem(&bytes).unwrap().trailer.has(b"Prev"));
    for file in [input, output, plan] {
        remove_file(file).unwrap();
    }
}
