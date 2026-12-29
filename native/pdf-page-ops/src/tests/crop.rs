fn crop_pages(document: &mut Document, pages: &[u32], margins: CropMargins) -> Result<()> {
    let source = save_document_to_bytes(document)?;
    let mutations = NativeMutationsFile {
        page_crops: pages
            .iter()
            .map(|page| PageCropMutation {
                page_index: page - 1,
                top: margins.top,
                bottom: margins.bottom,
                left: margins.left,
                right: margins.right,
                physical: margins.physical,
            })
            .collect(),
        ..NativeMutationsFile::default()
    };
    let result = append_native_mutations_to_bytes(&source, &mutations, "D:20260923000000Z")?;
    *document = Document::load_mem(&result.data)?;
    Ok(())
}

fn remove_crop_from_pages(document: &mut Document, pages: &[u32]) -> Result<()> {
    let source = save_document_to_bytes(document)?;
    let mutations = NativeMutationsFile {
        page_crop_removals: pages.iter().map(|page| page - 1).collect(),
        ..NativeMutationsFile::default()
    };
    let result = append_native_mutations_to_bytes(&source, &mutations, "D:20260923000000Z")?;
    *document = Document::load_mem(&result.data)?;
    Ok(())
}

#[test]
fn crops_pages_using_inherited_media_box() {
    let (mut document, page_id) = create_test_document();

    crop_pages(
        &mut document,
        &[1],
        CropMargins {
            physical: false,
            top: 4.0,
            bottom: 3.0,
            left: 2.0,
            right: 1.0,
        },
    )
    .unwrap();

    assert_eq!(crop_box(&document, page_id), vec![2.0, 3.0, 199.0, 96.0]);
}

#[test]
fn reversed_and_inherited_crop_boxes_preserve_visible_geometry_and_saved_crop() {
    for inherited in [false, true] {
        for corners in [
            [20.0_f32, 10.0, 180.0, 90.0],
            [180.0, 90.0, 20.0, 10.0],
            [180.0, 10.0, 20.0, 90.0],
            [20.0, 90.0, 180.0, 10.0],
        ] {
            let (mut document, page_id) = create_test_document();
            let parent_id = document
                .get_dictionary(page_id)
                .unwrap()
                .get(b"Parent")
                .unwrap()
                .as_reference()
                .unwrap();
            document
                .get_dictionary_mut(if inherited { parent_id } else { page_id })
                .unwrap()
                .set("CropBox", corners.map(Object::Real).to_vec());
            let geometry = get_page_geometry(&document, 1).unwrap();
            let visible = geometry
                .crop_box
                .expect("valid CropBox must remain visible");
            assert_eq!(
                [visible.x1, visible.y1, visible.x2, visible.y2],
                [20.0, 10.0, 180.0, 90.0]
            );

            // The renderer selects the middle of the visible CropBox; the
            // mutation protocol expresses that selection as MediaBox margins.
            let margins = CropMargins {
                physical: false,
                top: geometry.media_box.y2 - (visible.y1 + visible.height() * 0.75),
                bottom: visible.y1 + visible.height() * 0.25 - geometry.media_box.y1,
                left: visible.x1 + visible.width() * 0.375 - geometry.media_box.x1,
                right: geometry.media_box.x2 - (visible.x1 + visible.width() * 0.75),
            };
            let mut original_bytes = Vec::new();
            document.save_to(&mut original_bytes).unwrap();
            let mut incremental = IncrementalDocument::from_document(
                Document::load_mem(&original_bytes).unwrap(),
                original_bytes.len() as u64,
                original_bytes.last().copied(),
            );
            crop_pages(&mut document, &[1], margins).unwrap();
            crop_pages_incremental(&mut incremental, &[1], margins).unwrap();
            assert_eq!(crop_box(&document, page_id), [80.0, 30.0, 140.0, 70.0]);
            assert_eq!(
                crop_box(&incremental.new_document, page_id),
                [80.0, 30.0, 140.0, 70.0]
            );
            let mut rewritten_bytes = Vec::new();
            document.save_to(&mut rewritten_bytes).unwrap();
            let revision = build_incremental_revision(&mut incremental).unwrap();
            original_bytes.extend(revision);
            for bytes in [rewritten_bytes, original_bytes] {
                let saved = Document::load_mem(&bytes).unwrap();
                assert_eq!(crop_box(&saved, page_id), [80.0, 30.0, 140.0, 70.0]);
                let visible = get_page_geometry(&saved, 1).unwrap().crop_box.unwrap();
                assert_eq!([visible.width(), visible.height()], [60.0, 40.0]);
            }
        }
    }
}

#[test]
fn page_boxes_still_reject_zero_area_and_nonfinite_corners() {
    for corners in [
        [20.0_f32, 10.0, 20.0, 90.0],
        [20.0, 10.0, 180.0, 10.0],
        [f32::NAN, 10.0, 180.0, 90.0],
        [20.0, 10.0, f32::INFINITY, 90.0],
        [20.0, f32::NEG_INFINITY, 180.0, 90.0],
    ] {
        let (mut document, page_id) = create_test_document();
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("CropBox", corners.map(Object::Real).to_vec());
        assert!(resolve_inherited_box(&document, page_id, b"CropBox").is_err());
        // Invalid optional CropBoxes retain the established MediaBox fallback.
        assert!(get_page_geometry(&document, 1).unwrap().crop_box.is_none());
    }
}

#[test]
fn annotation_rectangles_accept_all_four_corner_orders_and_reject_degenerate() {
    let document = Document::with_version("1.7");
    let ascending = Object::Array([20.0_f32, 10.0, 180.0, 90.0].map(Object::Real).to_vec());
    let rect = parse_rect(&ascending).unwrap();
    assert_eq!(
        [rect.x1, rect.y1, rect.x2, rect.y2],
        [20.0, 10.0, 180.0, 90.0]
    );
    // Strict `parse_rect` stays ordered for newly written rectangles.
    for corners in [
        [180.0_f32, 90.0, 20.0, 10.0],
        [180.0, 10.0, 20.0, 90.0],
        [20.0, 90.0, 180.0, 10.0],
    ] {
        let array = Object::Array(corners.map(Object::Real).to_vec());
        assert!(parse_rect(&array).is_err());
        let dict = dictionary! { "Rect" => array };
        let normalized = read_annotation_rect(&document, &dict).unwrap();
        assert_eq!(
            [normalized.x1, normalized.y1, normalized.x2, normalized.y2],
            [20.0, 10.0, 180.0, 90.0]
        );
    }
    // Zero area and non-finite coordinates are refused everywhere.
    for corners in [
        [20.0_f32, 10.0, 20.0, 90.0],
        [20.0, 10.0, 180.0, 10.0],
        [f32::NAN, 10.0, 180.0, 90.0],
        [20.0, 10.0, f32::INFINITY, 90.0],
        [20.0, f32::NEG_INFINITY, 180.0, 90.0],
    ] {
        let array = Object::Array(corners.map(Object::Real).to_vec());
        assert!(parse_rect(&array).is_err());
        let dict = dictionary! { "Rect" => array };
        assert!(read_annotation_rect(&document, &dict).is_err());
    }
    // Preserve exact IEEE f32->f64 values even on incremental sources with real spellings
    // (avoiding decimal shortest-string re-rounding shifts at large crop origins).
    let mut inc = IncrementalDocument::from_document(document, 100, Some(b'\n'));
    inc.record_real_spellings(
        (1, 0),
        b"MediaBox",
        vec![(b"MediaBox[0]".as_slice().into(), 1.5_f32.to_bits(), "1.500".into())],
    );
    assert!(PdfObjectSource::has_real_spellings(&inc));
    let large = [10_616.681_f32, 11_614.385_f32, 10_583.319_f32, 11_585.615_f32];
    let dict = dictionary! { "Rect" => Object::Array(large.map(Object::Real).to_vec()) };
    let rect = read_annotation_rect(&inc, &dict).unwrap();
    assert_eq!(
        [rect.x1, rect.y1, rect.x2, rect.y2],
        [
            f64::from(large[2]),
            f64::from(large[3]),
            f64::from(large[0]),
            f64::from(large[1]),
        ]
    );
}

#[test]
fn reversed_and_inherited_media_boxes_preserve_visible_geometry_and_saved_crop() {
    for inherited in [false, true] {
        for corners in [
            [20.0_f32, 10.0, 180.0, 90.0],
            [180.0, 90.0, 20.0, 10.0],
            [180.0, 10.0, 20.0, 90.0],
            [20.0, 90.0, 180.0, 10.0],
        ] {
            let (mut document, page_id) = create_test_document();
            let parent_id = document
                .get_dictionary(page_id)
                .unwrap()
                .get(b"Parent")
                .unwrap()
                .as_reference()
                .unwrap();
            document
                .get_dictionary_mut(page_id)
                .unwrap()
                .remove(b"MediaBox");
            document
                .get_dictionary_mut(if inherited { parent_id } else { page_id })
                .unwrap()
                .set("MediaBox", corners.map(Object::Real).to_vec());
            let geometry = get_page_geometry(&document, 1).unwrap();
            let media = geometry.media_box;
            assert_eq!(
                [media.x1, media.y1, media.x2, media.y2],
                [20.0, 10.0, 180.0, 90.0]
            );
            assert!(geometry.crop_box.is_none());
            let margins = CropMargins {
                physical: false,
                top: 4.0,
                bottom: 3.0,
                left: 2.0,
                right: 1.0,
            };
            let mut original_bytes = Vec::new();
            document.save_to(&mut original_bytes).unwrap();
            let mut incremental = IncrementalDocument::from_document(
                Document::load_mem(&original_bytes).unwrap(),
                original_bytes.len() as u64,
                original_bytes.last().copied(),
            );
            crop_pages(&mut document, &[1], margins).unwrap();
            crop_pages_incremental(&mut incremental, &[1], margins).unwrap();
            let mut rewritten_bytes = Vec::new();
            document.save_to(&mut rewritten_bytes).unwrap();
            original_bytes.extend(build_incremental_revision(&mut incremental).unwrap());
            for bytes in [rewritten_bytes, original_bytes] {
                let saved = Document::load_mem(&bytes).unwrap();
                assert_eq!(crop_box(&saved, page_id), [22.0, 13.0, 179.0, 86.0]);
                let visible = get_page_geometry(&saved, 1).unwrap().crop_box.unwrap();
                assert_eq!([visible.width(), visible.height()], [157.0, 73.0]);
            }
        }
    }
}

#[test]
fn page_box_validation_covers_both_keys_inheritance_and_every_nonfinite_coordinate() {
    let mut malformed = vec![
        vec![Object::Integer(0); 3],
        vec![Object::Integer(0); 5],
        vec![Object::Null; 4],
    ];
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for coordinate in 0..4 {
            let mut corners = [20.0_f32, 10.0, 180.0, 90.0];
            corners[coordinate] = value;
            malformed.push(corners.map(Object::Real).to_vec());
        }
    }
    let zero_area = vec![
        [20.0_f32, 10.0, 20.0, 90.0].map(Object::Real).to_vec(),
        [20.0_f32, 10.0, 180.0, 10.0].map(Object::Real).to_vec(),
    ];
    for key in [b"CropBox".as_slice(), b"MediaBox"] {
        for inherited in [false, true] {
            for corners in &malformed {
                let (mut document, page_id) = create_test_document();
                let parent_id = document
                    .get_dictionary(page_id)
                    .unwrap()
                    .get(b"Parent")
                    .unwrap()
                    .as_reference()
                    .unwrap();
                document.get_dictionary_mut(page_id).unwrap().remove(key);
                document
                    .get_dictionary_mut(if inherited { parent_id } else { page_id })
                    .unwrap()
                    .set(key, corners.clone());
                assert!(resolve_inherited_box(&document, page_id, key).is_err());
                if key == b"CropBox" {
                    assert!(get_page_geometry(&document, 1).unwrap().crop_box.is_none());
                } else {
                    assert!(get_page_geometry(&document, 1).is_err());
                }
            }
            for corners in &zero_area {
                let (mut document, page_id) = create_test_document();
                let parent_id = document
                    .get_dictionary(page_id)
                    .unwrap()
                    .get(b"Parent")
                    .unwrap()
                    .as_reference()
                    .unwrap();
                document.get_dictionary_mut(page_id).unwrap().remove(key);
                document
                    .get_dictionary_mut(if inherited { parent_id } else { page_id })
                    .unwrap()
                    .set(key, corners.clone());
                if key == b"CropBox" {
                    assert!(resolve_inherited_box(&document, page_id, key).is_err());
                    assert!(get_page_geometry(&document, 1).unwrap().crop_box.is_none());
                } else {
                    let media = resolve_inherited_box(&document, page_id, key).unwrap();
                    assert_eq!(
                        [media.x1, media.y1, media.x2, media.y2],
                        [0.0, 0.0, 612.0, 792.0]
                    );
                }
            }
        }
    }
}

#[test]
fn finite_pdf_number_extremes_keep_finite_rectangle_extents() {
    let object = Object::Array(
        [f32::MIN, f32::MIN, f32::MAX, f32::MAX]
            .map(Object::Real)
            .to_vec(),
    );
    let rect = parse_rect(&object).unwrap();
    assert!(rect.width().is_finite() && rect.height().is_finite());
    let (mut document, page_id) = create_test_document();
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("MediaBox", object);
    let media = resolve_inherited_box(&document, page_id, b"MediaBox").unwrap();
    assert_eq!(
        [media.width(), media.height()],
        [rect.width(), rect.height()]
    );
}

#[test]
fn path_crop_and_remove_crop_append_page_dictionary_revisions() {
    let pdf = temp_pdf_path("path-crop");
    let pages_file = temp_pdf_path("path-crop-pages");
    let (mut document, page_id) = create_test_document();
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Rotate", 180);
    document
        .save(&pdf)
        .expect("test PDF should be serializable");
    std::fs::write(&pages_file, b"1\n").unwrap();

    crate::test_requests::execute(Op::CropFile, &[&pdf], Some(&pdf), 0, &[1], &serde_json::to_vec(&serde_json::json!({"top": 4.1, "bottom": 3.2, "left": 2.3, "right": 1.4})).unwrap())
    .expect("path crop should append a revision");

    let cropped = Document::load(&pdf).unwrap();
    let cropped_page = cropped.get_dictionary(page_id).unwrap();
    assert_eq!(
        crop_box(&cropped, page_id),
        [2.3_f32, 3.2, 198.6, 95.9].map(f64::from).to_vec()
    );
    assert_eq!(cropped_page.get(b"Rotate").unwrap().as_i64().unwrap(), 180);

    crate::test_requests::execute(
        Op::SaveMutations,
        &[&pdf],
        Some(&pdf),
        0,
        &[],
        br#"{"pageCropRemovals":[0]}"#,
    )
    .expect("path crop removal should append a revision");

    let restored = Document::load(&pdf).unwrap();
    let restored_page = restored.get_dictionary(page_id).unwrap();
    assert_eq!(crop_box(&restored, page_id), vec![0.0, 0.0, 200.0, 100.0]);
    assert_eq!(restored_page.get(b"Rotate").unwrap().as_i64().unwrap(), 180);

    std::fs::remove_file(pdf).unwrap();
    std::fs::remove_file(pages_file).unwrap();
}

#[test]
fn page_geometry_writes_json() {
    let pdf = temp_pdf_path("page-geometry-input");
    let (mut document, page_id) = create_test_document();
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("UserUnit", 2);
    document.save(&pdf).unwrap();

    let mut output = Vec::new();
    write_page_geometry(&pdf, 1, &mut output).unwrap();

    let geometry: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(geometry["mediaBox"]["x"], 0.0);
    assert_eq!(geometry["mediaBox"]["y"], 0.0);
    assert_eq!(geometry["mediaBox"]["width"], 200.0);
    assert_eq!(geometry["mediaBox"]["height"], 100.0);
    assert_eq!(geometry["cropBox"], serde_json::Value::Null);
    assert_eq!(geometry["rotation"], 0);
    assert_eq!(geometry["userUnit"], 2.0);

    remove_file(pdf).unwrap();
}

#[test]
fn request_crops_a_physical_inch_on_a_user_unit_two_page() {
    let pdf = temp_pdf_path("physical-crop");
    let pages = temp_pdf_path("physical-crop-pages");
    let (mut document, page_id) = create_test_document();
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("UserUnit", 2);
    document.save(&pdf).unwrap();
    std::fs::write(&pages, b"1\n").unwrap();
    crate::test_requests::execute(Op::CropFile, &[&pdf], Some(&pdf), 1, &[1], br#"{"top":0,"bottom":0,"left":72,"right":0}"#).unwrap();
    let reopened = Document::load(&pdf).unwrap();
    assert_eq!(crop_box(&reopened, page_id), vec![36.0, 0.0, 200.0, 100.0]);
    let geometry = get_page_geometry(&reopened, 1).unwrap();
    assert_eq!(geometry.user_unit, 2.0);
    assert_eq!(
        geometry.crop_box.unwrap().x1 * geometry.user_unit / 72.0,
        1.0
    );
    remove_file(pdf).unwrap();
    remove_file(pages).unwrap();
}

#[test]
fn resolves_high_index_geometry_without_a_dense_page_map() {
    let (document, _first_page_id, last_page_id) = create_sparse_million_page_document();
    let source = NoDensePageIds(&document);

    reset_page_tree_node_read_count();
    let geometry = get_page_geometry(&source, 1_000_000).unwrap();

    assert_eq!(geometry.media_box.width(), 200.0);
    assert_eq!(geometry.media_box.height(), 100.0);
    assert_eq!(geometry.rotation, 0);
    assert!(page_tree_node_read_count() < 100);
    assert_eq!(
        PageTreeResolver::new(&source)
            .unwrap()
            .page_id(&source, 1_000_000)
            .unwrap(),
        last_page_id
    );
}

#[test]
fn crops_high_index_page_without_walking_the_page_tree() {
    let (document, _first_page_id, last_page_id) = create_sparse_million_page_document();
    let mut incremental = IncrementalDocument::from_document(document, 0, None);

    reset_page_tree_node_read_count();
    crop_pages_incremental(
        &mut incremental,
        &[1_000_000],
        CropMargins {
            physical: false,
            top: 4.0,
            bottom: 3.0,
            left: 2.0,
            right: 1.0,
        },
    )
    .unwrap();

    assert!(page_tree_node_read_count() < 100);
    assert_eq!(
        crop_box(&incremental.new_document, last_page_id),
        vec![2.0, 3.0, 199.0, 96.0]
    );
}

#[test]
fn remove_crop_preflights_every_selected_page_before_mutating_any_page() {
    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let first_page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
    });
    let second_page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 1.into()],
    });
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(first_page_id), Object::Reference(second_page_id)],
            "Count" => 2,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    let mut incremental = IncrementalDocument::from_document(document, 0, None);

    let error = remove_crop_from_pages_incremental(&mut incremental, &[1, 2])
        .expect_err("a malformed second-page media box must reject the operation");

    assert!(error.to_string().contains("Invalid PDF rectangle dimensions"));
    assert!(!incremental.new_document.has_object(first_page_id));
    assert!(!incremental.new_document.has_object(second_page_id));
}

#[test]
fn crop_postcondition_failure_does_not_publish_staged_output() {
    let input = temp_pdf_path("crop-postcondition-input");
    let output = temp_pdf_path("crop-postcondition-output");
    let (mut document, page_id) = create_test_document();
    document.save(&input).unwrap();
    write(&output, b"keep this output").unwrap();

    let mut incremental = IncrementalDocument::load(&input).unwrap();
    crop_pages_incremental(
        &mut incremental,
        &[1],
        CropMargins {
            physical: false,
            top: 4.0,
            bottom: 3.0,
            left: 2.0,
            right: 1.0,
        },
    )
    .unwrap();
    set_page_crop_box_on_store(
        &mut incremental,
        page_id,
        PdfRect {
            x1: 0.0,
            y1: 0.0,
            x2: 1.0,
            y2: 1.0,
        },
        false,
    )
    .unwrap();

    let error = append_incremental_page_revision(
        &input,
        &output,
        &mut incremental,
        &[1],
        CropRevisionExpectation::Margins(CropMargins {
            physical: false,
            top: 4.0,
            bottom: 3.0,
            left: 2.0,
            right: 1.0,
        }),
    )
    .expect_err("invalid crop postconditions must prevent publication");

    assert!(error
        .to_string()
        .contains("Crop postcondition failed for page 1"));
    assert_eq!(read(&output).unwrap(), b"keep this output");
    remove_file(input).unwrap();
    remove_file(output).unwrap();
}

/// A one-page PDF whose objects sit before a sparse gap that stands in for
/// page images, with its cross-reference table past the old eager ceiling.
/// `suffix` follows the startxref value and `trailing` the terminal %%EOF.
#[cfg(unix)]
fn write_large_sparse_pdf(pdf: &Path, suffix: &str, trailing: &[u8]) {
    use std::{
        fs::File,
        io::{Seek, SeekFrom, Write},
    };
    const LARGE_SOURCE_OFFSET: u64 = 512 * 1024 * 1024 + 1024;
    let mut source = File::create(pdf).unwrap();
    source.write_all(b"%PDF-1.4\n").unwrap();
    let mut offsets = Vec::new();
    for object in [
        "1 0 obj\n<</Type/Catalog/Pages 2 0 R>>\nendobj\n",
        "2 0 obj\n<</Type/Pages/Count 1/Kids[3 0 R]/MediaBox[0 0 200 100]>>\nendobj\n",
        "3 0 obj\n<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/CustomKey/keep>>\nendobj\n",
    ] {
        offsets.push(source.stream_position().unwrap());
        source.write_all(object.as_bytes()).unwrap();
    }
    source.seek(SeekFrom::Start(LARGE_SOURCE_OFFSET)).unwrap();
    source
        .write_all(b"xref\n0 4\n0000000000 65535 f \n")
        .unwrap();
    for offset in offsets {
        writeln!(source, "{offset:010} 00000 n ").unwrap();
    }
    source
        .write_all(b"trailer\n<</Size 4/Root 1 0 R>>\nstartxref\n")
        .unwrap();
    writeln!(source, "{LARGE_SOURCE_OFFSET}{suffix}").unwrap();
    source.write_all(b"%%EOF\n").unwrap();
    source.write_all(trailing).unwrap();
    source.sync_all().unwrap();
    assert!(source.metadata().unwrap().len() > MAX_ENCODED_PDF_BYTES as u64);
}

#[cfg(unix)]
#[test]
fn a_large_base_whose_startxref_value_is_not_an_integer_takes_no_append() {
    let pdf = temp_pdf_path("large-startxref-suffix");
    let pages_file = temp_pdf_path("large-startxref-suffix-pages");
    write_large_sparse_pdf(&pdf, "x", b"");
    std::fs::write(&pages_file, b"1\n").unwrap();
    let len = std::fs::metadata(&pdf).unwrap().len();
    assert!(matches!(
        append_admission(&pdf).unwrap(),
        AppendAdmission::Repairable { .. }
    ));
    let error = crate::test_requests::execute(
        Op::SaveMutations,
        &[&pdf],
        Some(&pdf),
        0,
        &[],
        br#"{"pageCropRemovals":[0]}"#,
    )
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<NativeError>().unwrap().code,
        NativeErrorCode::CorruptXref
    );
    assert_eq!(std::fs::metadata(&pdf).unwrap().len(), len);
    std::fs::remove_file(pdf).unwrap();
    std::fs::remove_file(pages_file).unwrap();
}

#[cfg(unix)]
#[test]
fn large_path_crop_and_remove_crop_read_the_source_by_index() {
    use std::{
        fs::File,
        io::{Read, Seek, SeekFrom, Write},
    };

    let pdf = temp_pdf_path("large-path-crop");
    let pages_file = temp_pdf_path("large-path-crop-pages");
    // 600 NUL bytes follow the terminal %%EOF, as qpdf reads without recovery.
    write_large_sparse_pdf(&pdf, "", &[0; 600]);

    let mut geometry = Vec::new();
    write_page_geometry(&pdf, 1, &mut geometry).expect("large path geometry reads by index");
    let geometry: serde_json::Value = serde_json::from_slice(&geometry).unwrap();
    assert_eq!(geometry["mediaBox"]["width"], 200.0);
    assert_eq!(geometry["mediaBox"]["height"], 100.0);
    for metadata_only in [true, false] {
        let sizes = temp_pdf_path("large-path-crop-sizes");
        crate::test_requests::execute(Op::ReadPageSizesSidecar, &[&pdf], Some(&sizes), u32::from(metadata_only), &[], b"").expect("large path sizes read by index");
        let lines = std::fs::read_to_string(&sizes).unwrap();
        std::fs::remove_file(&sizes).unwrap();
        let chunk: serde_json::Value = serde_json::from_str(lines.lines().nth(1).unwrap()).unwrap();
        let page = &chunk["pages"][0];
        assert_eq!(page["widthPoints"], 200.0, "{lines}");
        assert_eq!(page["heightPoints"], 100.0, "{lines}");
    }

    std::fs::write(&pages_file, b"1\n").unwrap();
    let original_len = std::fs::metadata(&pdf).unwrap().len();
    crate::test_requests::execute(Op::CropFile, &[&pdf], Some(&pdf), 0, &[1], &serde_json::to_vec(&serde_json::json!({"top": 4.0, "bottom": 3.0, "left": 2.0, "right": 1.0})).unwrap())
    .expect("large path crop should read the source by index");

    let after_crop_len = std::fs::metadata(&pdf).unwrap().len();
    let mut appended = Vec::new();
    let mut output = File::open(&pdf).unwrap();
    output.seek(SeekFrom::Start(original_len)).unwrap();
    output.read_to_end(&mut appended).unwrap();
    assert!(after_crop_len > original_len);
    let appended_text = String::from_utf8_lossy(&appended);
    assert!(appended_text.contains("/CropBox"));
    assert!(appended_text.contains("2 3 199 96"));
    assert!(appended_text.contains("/CustomKey/keep"));

    crate::test_requests::execute(
        Op::SaveMutations,
        &[&pdf],
        Some(&pdf),
        0,
        &[],
        br#"{"pageCropRemovals":[0]}"#,
    )
    .expect("large path crop removal should read the source by index");

    let mut appended_removal = Vec::new();
    let mut output = File::open(&pdf).unwrap();
    output.seek(SeekFrom::Start(after_crop_len)).unwrap();
    output.read_to_end(&mut appended_removal).unwrap();
    let appended_removal_text = String::from_utf8_lossy(&appended_removal);
    assert!(appended_removal_text.contains("/CropBox"));
    assert!(appended_removal_text.contains("0 0 200 100"));
    assert!(appended_removal_text.contains("/CustomKey/keep"));

    // Junk past qpdf's startxref window leaves no revision both read: no append.
    let mut junk = std::fs::OpenOptions::new().write(true).open(&pdf).unwrap();
    junk.seek(SeekFrom::End(0)).unwrap();
    junk.write_all(&[b'x'; 4096]).unwrap();
    drop(junk);
    let error = crate::test_requests::execute(
        Op::SaveMutations,
        &[&pdf],
        Some(&pdf),
        0,
        &[],
        br#"{"pageCropRemovals":[0]}"#,
    )
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<NativeError>().unwrap().code,
        NativeErrorCode::CorruptXref
    );

    std::fs::remove_file(pdf).unwrap();
    std::fs::remove_file(pages_file).unwrap();
}

#[test]
fn remove_crop_restores_media_box() {
    let (mut document, page_id) = create_test_document();

    crop_pages(
        &mut document,
        &[1],
        CropMargins {
            physical: false,
            top: 4.0,
            bottom: 3.0,
            left: 2.0,
            right: 1.0,
        },
    )
    .unwrap();
    remove_crop_from_pages(&mut document, &[1]).unwrap();

    assert_eq!(crop_box(&document, page_id), vec![0.0, 0.0, 200.0, 100.0]);
}

#[test]
fn rejects_crop_when_margins_consume_page() {
    let (mut document, page_id) = create_test_document();

    let error = crop_pages(
        &mut document,
        &[1],
        CropMargins {
            physical: false,
            top: 100.0,
            bottom: 0.0,
            left: 0.0,
            right: 0.0,
        },
    )
    .expect_err("consuming margins must reject the whole operation");

    assert!(error.to_string().contains("consume page 1"));
    assert!(document
        .get_dictionary(page_id)
        .unwrap()
        .get(b"CropBox")
        .is_err());
}

#[test]
fn preflights_every_selected_page_before_mutating_any_page() {
    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let first_page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
    });
    let second_page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
    });
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(first_page_id), Object::Reference(second_page_id)],
            "Count" => 2,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);

    let error = crop_pages(
        &mut document,
        &[1, 2],
        CropMargins {
            physical: false,
            top: 11.0,
            bottom: 10.0,
            left: 1.0,
            right: 1.0,
        },
    )
    .expect_err("second-page preflight must reject the whole operation");

    assert!(error.to_string().contains("consume page 2"));
    assert!(document
        .get_dictionary(first_page_id)
        .unwrap()
        .get(b"CropBox")
        .is_err());
    assert!(document
        .get_dictionary(second_page_id)
        .unwrap()
        .get(b"CropBox")
        .is_err());
}

#[test]
fn rejects_non_finite_or_negative_margins_before_mutation() {
    for invalid_margin in [f64::NAN, f64::INFINITY, -1.0] {
        let (mut document, page_id) = create_test_document();
        let error = crop_pages(
            &mut document,
            &[1],
            CropMargins {
                physical: false,
                top: invalid_margin,
                bottom: 0.0,
                left: 0.0,
                right: 0.0,
            },
        )
        .expect_err("invalid margin must fail");

        assert!(error.to_string().contains("Invalid top crop margin"));
        assert!(document
            .get_dictionary(page_id)
            .unwrap()
            .get(b"CropBox")
            .is_err());
    }
}

/// Width each form draws at on the printed sheet: the sheet's `cm` scale times
/// the form's own /Matrix, times its /BBox width.
fn printed_form_widths(document: &Document) -> Vec<f64> {
    let page_id = *document.get_pages().values().next().unwrap();
    let page = document.get_dictionary(page_id).unwrap();
    let xobjects = page
        .get(b"Resources")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"XObject")
        .unwrap()
        .as_dict()
        .unwrap();
    let contents = page.get(b"Contents").unwrap().as_reference().unwrap();
    let content = document
        .get_object(contents)
        .unwrap()
        .as_stream()
        .unwrap()
        .decompressed_content()
        .unwrap();
    let tokens = String::from_utf8(content).unwrap();
    let tokens = tokens.split_whitespace().collect::<Vec<_>>();
    let number = |token: &str| token.parse::<f64>().unwrap();
    let mut widths = Vec::new();
    for index in tokens
        .iter()
        .enumerate()
        .filter(|(_, token)| **token == "cm")
        .map(|(index, _)| index)
    {
        let placement = number(tokens[index - 6]);
        let name = tokens[index + 1].trim_start_matches('/').as_bytes();
        let form = document
            .get_object(xobjects.get(name).unwrap().as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        let matrix = form.dict.get(b"Matrix").unwrap().as_array().unwrap();
        let bbox = form.dict.get(b"BBox").unwrap().as_array().unwrap();
        let [x1, _, x2, _] = [0, 1, 2, 3].map(|slot| number_value(document, &bbox[slot]));
        widths.push(placement * number_value(document, &matrix[0]) * (x2 - x1));
    }
    widths
}

fn number_value(document: &Document, object: &Object) -> f64 {
    let object = document.dereference(object).unwrap().1;
    match object {
        Object::Integer(value) => *value as f64,
        Object::Real(value) => f64::from(*value),
        _ => panic!("expected a number, found {object:?}"),
    }
}

#[test]
fn facing_print_keeps_a_user_unit_two_page_at_twice_the_size_of_a_user_unit_one_page() {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let mut kids = Vec::new();
    for user_unit in [1, 2] {
        let content = document.add_object(Stream::new(
            Dictionary::new(),
            b"0 0 1 rg 0 0 10 10 re f".to_vec(),
        ));
        kids.push(Object::Reference(document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
            "UserUnit" => user_unit,
            "Contents" => content,
        })));
    }
    document.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => 2,
        }),
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);

    build_print_layout(
        &mut document,
        None,
        PrintViewMode::Facing,
        PrintOrientation::Portrait,
    )
    .unwrap();
    let widths = printed_form_widths(&document);
    assert_eq!(widths.len(), 2);
    assert_approximately(widths[1] / widths[0], 2.0);
}

#[cfg(unix)]
#[test]
fn a_large_base_whose_startxref_value_ends_at_a_vertical_tab_takes_an_append() {
    let pdf = temp_pdf_path("large-startxref-vertical-tab");
    let pages_file = temp_pdf_path("large-startxref-vertical-tab-pages");
    // qpdf's tokenizer ends the integer at \v, as it does at any space.
    write_large_sparse_pdf(&pdf, "\x0b", b"");
    std::fs::write(&pages_file, b"1\n").unwrap();
    let len = std::fs::metadata(&pdf).unwrap().len();
    crate::test_requests::execute(
        Op::SaveMutations,
        &[&pdf],
        Some(&pdf),
        0,
        &[],
        br#"{"pageCropRemovals":[0]}"#,
    )
    .expect("a startxref value ended by \\v is qpdf's terminal revision");
    let new_len = std::fs::metadata(&pdf).unwrap().len();
    assert!(new_len > len);
    let (xref, _) = read_terminal_xref(&pdf, new_len).unwrap();
    assert!(xref >= len);
    let mut geometry = Vec::new();
    write_page_geometry(&pdf, 1, &mut geometry).unwrap();
    let geometry: serde_json::Value = serde_json::from_slice(&geometry).unwrap();
    assert_eq!(geometry["cropBox"], serde_json::Value::Null);
    std::fs::remove_file(pdf).unwrap();
    std::fs::remove_file(pages_file).unwrap();
}

#[test]
fn page_geometry_refuses_a_page_tree_whose_count_disagrees_with_its_leaves() {
    let pdf = temp_pdf_path("page-geometry-stale-count");
    let (mut document, _) = create_test_document();
    let pages = document
        .catalog()
        .unwrap()
        .get(b"Pages")
        .unwrap()
        .as_reference()
        .unwrap();
    document.get_dictionary_mut(pages).unwrap().set("Count", 2);
    document.save(&pdf).unwrap();
    for page in [1, 2] {
        let error = write_page_geometry(&pdf, page, &mut Vec::new()).unwrap_err();
        let error = error.downcast_ref::<NativeError>().unwrap();
        assert_eq!(error.code, NativeErrorCode::InvalidRequest, "page {page}");
        assert!(
            error.message.starts_with("The page tree is damaged"),
            "page {page}: {}",
            error.message
        );
    }
    remove_file(pdf).unwrap();
}

#[test]
fn range_read_geometry_table_single_page_and_append_admission_skip_stream_payloads() {
    use std::cell::RefCell;

    struct GuardedSlice<'a> {
        bytes: &'a [u8],
        forbidden: (u64, u64),
        read_bytes: RefCell<u64>,
    }

    impl crate::pdf_source::ByteSource for &GuardedSlice<'_> {
        fn read_at(&self, offset: u64, dst: &mut [u8]) -> std::io::Result<()> {
            let end = offset
                .checked_add(dst.len() as u64)
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "overflow"))?;
            let (forbid_start, forbid_end) = self.forbidden;
            assert!(
                end <= forbid_start || offset >= forbid_end,
                "range read touched stream payload bytes ({offset}..{end} overlaps {forbid_start}..{forbid_end})"
            );
            let start = usize::try_from(offset).unwrap();
            let stop = usize::try_from(end).unwrap();
            dst.copy_from_slice(&self.bytes[start..stop]);
            *self.read_bytes.borrow_mut() += dst.len() as u64;
            Ok(())
        }

        fn copy_range(
            &self,
            _offset: u64,
            _len: u64,
            _output: &mut impl std::io::Write,
        ) -> std::io::Result<()> {
            panic!("range-read metadata inspection must not copy stream ranges")
        }
    }

    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let payload_marker = b"EVB_FORBIDDEN_STREAM_PAYLOAD_START";
    let mut payload = Vec::with_capacity(2 * 1024 * 1024);
    payload.extend_from_slice(payload_marker);
    payload.resize(2 * 1024 * 1024, b'Z');
    let mut stream_dict = Dictionary::new();
    stream_dict.set("Length", payload.len() as i64);
    let content_id = document.add_object(Stream::new(stream_dict, payload));
    let page1_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => content_id,
    });
    let page2_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 500.into(), 700.into()],
        "CropBox" => vec![20.into(), 30.into(), 420.into(), 630.into()],
        "Rotate" => 90,
        "UserUnit" => 2,
        "Contents" => content_id,
    });
    document.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page1_id.into(), page2_id.into()],
            "Count" => 2,
        }),
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);

    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    let marker_pos = bytes
        .windows(payload_marker.len())
        .position(|window| window == payload_marker)
        .expect("stream payload must appear verbatim");
    // Leave headroom for the 64 KiB header line scan and the 1 MiB terminal-xref tail window.
    let forbidden = (
        (marker_pos + 128 * 1024) as u64,
        (marker_pos + 900 * 1024) as u64,
    );
    let guarded = GuardedSlice {
        bytes: &bytes,
        forbidden,
        read_bytes: RefCell::new(0),
    };
    let len = bytes.len() as u64;

    let table_json = crate::read_page_geometry_table(&guarded, len, false).unwrap();
    let table: serde_json::Value = serde_json::from_slice(&table_json).unwrap();
    assert_eq!(table["pageCount"], 2);
    assert_eq!(table["pages"][0]["pageNumber"], 1);
    assert_eq!(table["pages"][0]["widthPoints"], 612.0);
    assert_eq!(table["pages"][0]["heightPoints"], 792.0);
    assert_eq!(table["pages"][0]["rotation"], 0);
    assert_eq!(table["pages"][0]["userUnit"], 1.0);
    assert_eq!(table["pages"][1]["pageNumber"], 2);
    assert_eq!(table["pages"][1]["xPoints"], 20.0);
    assert_eq!(table["pages"][1]["yPoints"], 30.0);
    assert_eq!(table["pages"][1]["widthPoints"], 400.0);
    assert_eq!(table["pages"][1]["heightPoints"], 600.0);
    assert_eq!(table["pages"][1]["rotation"], 90);
    assert_eq!(table["pages"][1]["userUnit"], 2.0);
    assert!(*guarded.read_bytes.borrow() < len / 4);

    let single = crate::page_geometry::get_page_geometry_from_source(&guarded, len, 2).unwrap();
    assert_eq!(single.rotation, 90);
    assert_eq!(single.user_unit, 2.0);
    assert_eq!(single.media_box.width(), 500.0);
    assert_eq!(single.crop_box.unwrap().width(), 400.0);

    let admission = crate::terminal_xref::append_admission_of_source(&guarded, len).unwrap();
    let byte_admission = crate::terminal_xref::append_admission_of_bytes(&bytes).unwrap();
    assert!(matches!(
        admission,
        crate::terminal_xref::AppendAdmission::Appendable
    ));
    assert!(matches!(
        byte_admission,
        crate::terminal_xref::AppendAdmission::Appendable
    ));

    // Corrupt startxref so append admission reports repairable by range too.
    let mut damaged = bytes.clone();
    let startxref_pos = damaged
        .windows(b"startxref".len())
        .rposition(|window| window == b"startxref")
        .unwrap();
    damaged.truncate(startxref_pos);
    damaged.extend_from_slice(b"startxref\n9\n%%EOF\n");
    let damaged_guarded = GuardedSlice {
        bytes: &damaged,
        forbidden,
        read_bytes: RefCell::new(0),
    };
    let damaged_admission =
        crate::terminal_xref::append_admission_of_source(&damaged_guarded, damaged.len() as u64)
            .unwrap();
    assert!(matches!(
        damaged_admission,
        crate::terminal_xref::AppendAdmission::Repairable { .. }
    ));
}

#[test]
fn range_read_geometry_resolves_chained_indirect_references() {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let width_num_id = document.add_object(Object::Real(480.0));
    let width_chain_id = document.add_object(Object::Reference(width_num_id));
    let media_box_id = document.add_object(Object::Array(vec![
        0.into(),
        0.into(),
        width_chain_id.into(),
        640.into(),
    ]));
    let media_box_chain_id = document.add_object(Object::Reference(media_box_id));
    let count_num_id = document.add_object(Object::Integer(1));
    let count_chain_id = document.add_object(Object::Reference(count_num_id));
    let rotate_num_id = document.add_object(Object::Integer(270));
    let rotate_chain_id = document.add_object(Object::Reference(rotate_num_id));
    let user_unit_num_id = document.add_object(Object::Real(1.5));
    let user_unit_chain_id = document.add_object(Object::Reference(user_unit_num_id));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => media_box_chain_id,
        "Rotate" => rotate_chain_id,
        "UserUnit" => user_unit_chain_id,
    });
    let kids_array_id = document.add_object(Object::Array(vec![page_id.into()]));
    let kids_chain_id = document.add_object(Object::Reference(kids_array_id));
    document.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids_chain_id,
            "Count" => count_chain_id,
        }),
    );
    let pages_chain_id = document.add_object(Object::Reference(pages_id));
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_chain_id,
    });
    document.trailer.set("Root", catalog_id);

    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    let len = bytes.len() as u64;

    crate::pdf_source::validate_page_tree_source(bytes.as_slice(), len).unwrap();

    let table_json = crate::read_page_geometry_table(bytes.as_slice(), len, false).unwrap();
    let table: serde_json::Value = serde_json::from_slice(&table_json).unwrap();
    assert_eq!(table["pageCount"], 1);
    assert_eq!(table["pages"][0]["widthPoints"], 480.0);
    assert_eq!(table["pages"][0]["heightPoints"], 640.0);
    assert_eq!(table["pages"][0]["rotation"], 270);
    assert_eq!(table["pages"][0]["userUnit"], 1.5);

    let single =
        crate::page_geometry::get_page_geometry_from_source(bytes.as_slice(), len, 1).unwrap();
    assert_eq!(single.media_box.width(), 480.0);
    assert_eq!(single.media_box.height(), 640.0);
    assert_eq!(single.rotation, 270);
    assert_eq!(single.user_unit, 1.5);
}

#[test]
fn read_page_geometry_table_stops_immediately_on_shared_kids_dag_or_count_mismatch() {
    // 25-level binary DAG has 2^25 (~33.5M) virtual leaves while declaring /Count 1.
    let mut dag_doc = Document::with_version("1.7");
    let leaf_id = dag_doc.add_object(dictionary! {
        "Type" => "Page",
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
    });
    let mut child_id = leaf_id;
    for _ in 0..25 {
        let node_id = dag_doc.new_object_id();
        dag_doc.objects.insert(
            node_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![child_id.into(), child_id.into()],
                "Count" => 1,
            }),
        );
        child_id = node_id;
    }
    let catalog_id = dag_doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => child_id,
    });
    dag_doc.trailer.set("Root", catalog_id);

    let mut dag_bytes = Vec::new();
    dag_doc.save_to(&mut dag_bytes).unwrap();
    let error = crate::read_page_geometry_table(dag_bytes.as_slice(), dag_bytes.len() as u64, false)
        .expect_err("shared-subtree DAG exceeding /Count must fail immediately");
    let native_error = error
        .downcast_ref::<NativeError>()
        .expect("DAG refusal must carry NativeError");
    assert_eq!(native_error.code, NativeErrorCode::CorruptXref);

    // Fewer reachable leaves than declared /Count (e.g. an empty middle branch claiming
    // /Count 1, so both-ends validation passes but the full walk visits only 2 of 3 pages)
    // must also fail with CorruptXref.
    let mut short_doc = Document::with_version("1.7");
    let pages_id = short_doc.new_object_id();
    let left_page_id = short_doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
    });
    let empty_middle_id = short_doc.add_object(dictionary! {
        "Type" => "Pages",
        "Parent" => pages_id,
        "Kids" => Vec::<Object>::new(),
        "Count" => 1,
    });
    let right_page_id = short_doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
    });
    short_doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![left_page_id.into(), empty_middle_id.into(), right_page_id.into()],
            "Count" => 3,
        }),
    );
    let short_catalog_id = short_doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    short_doc.trailer.set("Root", short_catalog_id);

    let mut short_bytes = Vec::new();
    short_doc.save_to(&mut short_bytes).unwrap();
    let short_error =
        crate::read_page_geometry_table(short_bytes.as_slice(), short_bytes.len() as u64, false)
            .expect_err("under-populated page tree must fail");
    let short_native = short_error
        .downcast_ref::<NativeError>()
        .expect("count mismatch must carry NativeError");
    assert_eq!(short_native.code, NativeErrorCode::CorruptXref);

    // 45-level empty-subtree shared /Pages DAG (2^45 internal visits if revisited)
    // alongside 1 valid leaf page with root /Count 1 must fail immediately with CorruptXref.
    let mut empty_dag_doc = Document::with_version("1.7");
    let leaf_page_id = empty_dag_doc.add_object(dictionary! {
        "Type" => "Page",
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
    });
    let mut dag_child_id = empty_dag_doc.add_object(dictionary! {
        "Type" => "Pages",
        "Kids" => Vec::<Object>::new(),
        "Count" => 0,
    });
    for _ in 0..45 {
        let node_id = empty_dag_doc.new_object_id();
        empty_dag_doc.objects.insert(
            node_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![dag_child_id.into(), dag_child_id.into()],
                "Count" => 0,
            }),
        );
        dag_child_id = node_id;
    }
    let empty_dag_root_id = empty_dag_doc.add_object(dictionary! {
        "Type" => "Pages",
        "Kids" => vec![leaf_page_id.into(), dag_child_id.into()],
        "Count" => 1,
    });
    let empty_dag_catalog_id = empty_dag_doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => empty_dag_root_id,
    });
    empty_dag_doc.trailer.set("Root", empty_dag_catalog_id);

    let mut empty_dag_bytes = Vec::new();
    empty_dag_doc.save_to(&mut empty_dag_bytes).unwrap();
    let empty_dag_error =
        crate::read_page_geometry_table(empty_dag_bytes.as_slice(), empty_dag_bytes.len() as u64, false)
            .expect_err("empty-subtree shared /Pages DAG must fail immediately");
    let empty_dag_native = empty_dag_error
        .downcast_ref::<NativeError>()
        .expect("empty-subtree DAG refusal must carry NativeError");
    assert_eq!(empty_dag_native.code, NativeErrorCode::CorruptXref);

    // Consistent-count leaf-duplicating DAG (17-level binary DAG -> 2^17 = 131,072
    // duplicated leaves matching /Count 131072) must be rejected as a non-tree DAG.
    let mut dup_dag_doc = Document::with_version("1.7");
    let dup_leaf_id = dup_dag_doc.add_object(dictionary! {
        "Type" => "Page",
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
    });
    let mut dup_child_id = dup_leaf_id;
    let mut dup_count: i64 = 1;
    for _ in 0..17 {
        dup_count *= 2;
        let node_id = dup_dag_doc.new_object_id();
        dup_dag_doc.objects.insert(
            node_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![dup_child_id.into(), dup_child_id.into()],
                "Count" => dup_count,
            }),
        );
        dup_child_id = node_id;
    }
    let dup_catalog_id = dup_dag_doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => dup_child_id,
    });
    dup_dag_doc.trailer.set("Root", dup_catalog_id);

    let mut dup_dag_bytes = Vec::new();
    dup_dag_doc.save_to(&mut dup_dag_bytes).unwrap();
    let dup_dag_error =
        crate::read_page_geometry_table(dup_dag_bytes.as_slice(), dup_dag_bytes.len() as u64, false)
            .expect_err("consistent-count shared /Kids DAG must be rejected");
    let dup_dag_native = dup_dag_error
        .downcast_ref::<NativeError>()
        .expect("consistent-count DAG refusal must carry NativeError");
    assert_eq!(dup_dag_native.code, NativeErrorCode::CorruptXref);
}

#[test]
fn geometry_continuation_chunks_parse_and_validate() {
    for payload in [
        br#"{"continuation":{"family":"pageRotations","chunkIndex":1,"chunkCount":2},"pageRotations":[{"pageIndex":0,"angle":90}]}"#.as_slice(),
        br#"{"continuation":{"family":"pageCrops","chunkIndex":1,"chunkCount":2},"pageCrops":[{"pageIndex":0,"top":1,"bottom":2,"left":3,"right":4}]}"#.as_slice(),
        br#"{"continuation":{"family":"pageCropRemovals","chunkIndex":1,"chunkCount":2},"pageCropRemovals":[0]}"#.as_slice(),
    ] {
        read_native_mutations_bytes(payload)
            .expect("geometry continuation chunk must parse and validate");
    }
    assert!(read_native_mutations_bytes(
        br#"{"continuation":{"family":"pageCrops","chunkIndex":1,"chunkCount":2},"pageRotations":[{"pageIndex":0,"angle":90}]}"#
    )
    .is_err());
}

#[test]
fn inherited_owner_handles_direct_indirect_null_dangling_empty_dict_and_errors() {
    // 1. Direct and indirect ancestor dictionaries, direct/indirect null, and dangling refs.
    for indirect_ancestor in [false, true] {
        for page_res in [
            None,
            Some(Object::Null),
            Some(Object::Reference((999, 0))), // dangling
        ] {
            let mut doc = Document::with_version("1.7");
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
            });
            let parent_res = if indirect_ancestor {
                let res_id = doc.add_object(dictionary! {
                    "Font" => dictionary! { "F1" => font_id },
                });
                Object::Reference(res_id)
            } else {
                Object::Dictionary(dictionary! {
                    "Font" => dictionary! { "F1" => font_id },
                })
            };
            let pages_id = doc.new_object_id();
            let mut page_dict = dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            };
            if let Some(res) = page_res.clone() {
                page_dict.set("Resources", res);
            }
            let page_id = doc.add_object(page_dict);
            doc.set_object(
                pages_id,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(page_id)],
                    "Count" => 1,
                    "Resources" => parent_res,
                },
            );
            let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog_id);

            assert_eq!(
                inherited_owner(&doc, page_id, b"Resources", None).unwrap(),
                Some(pages_id)
            );
            let resolved = page_resources(&doc, page_id).unwrap();
            assert!(resolved.has(b"Font"));
            let materialized = materialized_page_dictionary(&doc, page_id).unwrap();
            assert!(materialized.get(b"Resources").unwrap() != &Object::Null);
            let mut incremental = IncrementalDocument::from_document(doc, 0, None);
            prepare_incremental_overlay_page(&mut incremental, page_id).unwrap();
            assert!(page_resources(&incremental.new_document, page_id)
                .unwrap()
                .has(b"Font"));
        }
    }

    // 2. Indirect reference to `null` counts as NOT SET and inherits from ancestor.
    {
        let mut doc = Document::with_version("1.7");
        let null_id = doc.add_object(Object::Null);
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => Object::Reference(null_id),
            "Resources" => Object::Reference(null_id),
        });
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
                "MediaBox" => vec![0.into(), 0.into(), 240.into(), 180.into()],
                "Resources" => dictionary! { "XObject" => dictionary! {} },
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        assert_eq!(
            inherited_owner(&doc, page_id, b"MediaBox", None).unwrap(),
            Some(pages_id)
        );
        assert_eq!(
            inherited_owner(&doc, page_id, b"Resources", None).unwrap(),
            Some(pages_id)
        );
        let media = resolve_inherited_box(&doc, page_id, b"MediaBox").unwrap();
        assert_eq!([media.width(), media.height()], [240.0, 180.0]);
    }

    // 3. Explicit empty dictionary `<< >>` (direct and indirect) counts as SET and shadows ancestor.
    for indirect_empty in [false, true] {
        let mut doc = Document::with_version("1.7");
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let empty_res = if indirect_empty {
            Object::Reference(doc.add_object(Dictionary::new()))
        } else {
            Object::Dictionary(Dictionary::new())
        };
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => empty_res,
        });
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        assert_eq!(
            inherited_owner(&doc, page_id, b"Resources", None).unwrap(),
            Some(page_id)
        );
        let resolved = page_resources(&doc, page_id).unwrap();
        assert!(
            !resolved.has(b"Font"),
            "explicit empty /Resources << >> must shadow ancestor resources"
        );
    }

    // 4. Malformed wrong-type value is SET (not skipped as absent) and fails type validation.
    {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => Object::Integer(42),
        });
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
                "Resources" => dictionary! {},
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        assert_eq!(
            inherited_owner(&doc, page_id, b"Resources", None).unwrap(),
            Some(page_id)
        );
        assert!(page_resources(&doc, page_id).is_err());
    }

    // 5. Reference cycle error propagates rather than folding into absent.
    {
        let mut doc = Document::with_version("1.7");
        let cycle_id = doc.new_object_id();
        doc.set_object(cycle_id, Object::Reference(cycle_id));
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => Object::Reference(cycle_id),
        });
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
                "Resources" => dictionary! {},
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        assert!(inherited_owner(&doc, page_id, b"Resources", None).is_err());
    }
}

fn build_two_page_compat_doc(
    p1_parent: Option<ObjectId>,
    p1_media: Option<Object>,
    p1_resources: Option<Object>,
    root_media: Option<Object>,
    root_resources: Option<Object>,
    detached_parent: Option<(ObjectId, Dictionary)>,
) -> (Document, ObjectId, ObjectId, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let c1 = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 11 Tf 10 20 Td (FIRST) Tj ET\n".to_vec(),
    ));
    let c2 = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 11 Tf 10 20 Td (SECOND) Tj ET\n".to_vec(),
    ));
    let mut p1 = dictionary! {
        "Type" => "Page",
        "Contents" => c1,
    };
    if let Some(parent) = p1_parent {
        p1.set("Parent", parent);
    }
    if let Some(media) = p1_media {
        p1.set("MediaBox", media);
    }
    if let Some(res) = p1_resources {
        p1.set("Resources", res);
    }
    let p1_id = doc.add_object(p1);
    let p2_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 120.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => c2,
    });
    let mut pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => vec![Object::Reference(p1_id), Object::Reference(p2_id)],
        "Count" => 2,
    };
    if let Some(media) = root_media {
        pages_dict.set("MediaBox", media);
    }
    if let Some(res) = root_resources {
        pages_dict.set("Resources", res);
    } else if p1_parent.is_none() {
        // Allow caller to explicitly test absent /Resources too.
    }
    doc.set_object(pages_id, pages_dict);
    if let Some((detached_id, detached_dict)) = detached_parent {
        doc.set_object(detached_id, detached_dict);
    }
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    (doc, pages_id, p1_id, p2_id)
}

#[test]
fn missing_media_zero_media_and_missing_parent_support_read_crop_delete_reorder_and_notes() {
    let font_res = |doc: &mut Document| {
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        Object::Dictionary(dictionary! { "Font" => dictionary! { "F1" => font_id } })
    };

    // Case 1: missing-media (no MediaBox anywhere, no Resources on p1 either -> Letter + empty Resources on write)
    let (missing_media_doc, _, _, _) =
        build_two_page_compat_doc(None, None, None, None, None, None);
    // Attach proper /Parent to page 1 for missing-media (parent present, MediaBox absent everywhere)
    let mut missing_media_doc = missing_media_doc;
    let root_pages = missing_media_doc
        .catalog()
        .unwrap()
        .get(b"Pages")
        .unwrap()
        .as_reference()
        .unwrap();
    let p1 = missing_media_doc.get_pages()[&1];
    missing_media_doc
        .get_dictionary_mut(p1)
        .unwrap()
        .set("Parent", root_pages);

    // Case 2: zero-media (/MediaBox [0 0 0 0])
    let (mut zero_media_doc, pages_id, p1_zero, _) = build_two_page_compat_doc(
        None,
        Some(Object::Array(vec![0.into(), 0.into(), 0.into(), 0.into()])),
        None,
        None,
        None,
        None,
    );
    let res = font_res(&mut zero_media_doc);
    zero_media_doc
        .get_dictionary_mut(p1_zero)
        .unwrap()
        .set("Parent", pages_id);
    zero_media_doc
        .get_dictionary_mut(p1_zero)
        .unwrap()
        .set("Resources", res);

    // Case 3: missing-parent (no /Parent, no /MediaBox, no /Resources on p1; root /Pages sets 200x100 + Resources)
    let (mut missing_parent_doc, root_mp, _, _) = build_two_page_compat_doc(
        None,
        None,
        None,
        Some(Object::Array(vec![0.into(), 0.into(), 200.into(), 100.into()])),
        None,
        None,
    );
    let mp_res = font_res(&mut missing_parent_doc);
    missing_parent_doc
        .get_dictionary_mut(root_mp)
        .unwrap()
        .set("Resources", mp_res);

    for (label, doc, expected_w, expected_h) in [
        ("missing-media", missing_media_doc, 612.0, 792.0),
        ("zero-media", zero_media_doc, 612.0, 792.0),
        ("missing-parent", missing_parent_doc, 200.0, 100.0),
    ] {
        let bytes = save_document_to_bytes(&mut doc.clone()).unwrap();

        // Read: geometry, sizes, annotations
        let geom = get_page_geometry(&doc, 1).unwrap();
        assert_eq!(
            (geom.media_box.width(), geom.media_box.height()),
            (expected_w, expected_h),
            "{label} geometry"
        );
        let sizes = serde_json::to_value(crate::page_sizes::collect_page_sizes(&doc).unwrap().pages)
            .unwrap();
        assert_eq!(
            (
                sizes[0]["widthPoints"].as_f64().unwrap(),
                sizes[0]["heightPoints"].as_f64().unwrap(),
            ),
            (expected_w, expected_h),
            "{label} sizes"
        );

        // Crop + postconditions (writes explicit MediaBox [0 0 612 792] when absent/zero)
        let mut crop_doc = doc.clone();
        crop_pages(
            &mut crop_doc,
            &[1],
            CropMargins {
                physical: false,
                top: 10.0,
                bottom: 10.0,
                left: 10.0,
                right: 10.0,
            },
        )
        .unwrap();
        let cropped_geom = get_page_geometry(&crop_doc, 1).unwrap();
        let cropped = cropped_geom.crop_box.expect("crop box should be written");
        assert_eq!(
            (cropped.width(), cropped.height()),
            (expected_w - 20.0, expected_h - 20.0),
            "{label} crop"
        );
        if label != "missing-parent" {
            let p1_after = crop_doc.get_pages()[&1];
            assert!(
                crop_doc.get_dictionary(p1_after).unwrap().has(b"MediaBox"),
                "{label} crop must write explicit MediaBox"
            );
        }

        // Delete page 2 (keeps page 1, runs strict verify_written)
        let deleted = delete_browser_pdf_pages(&bytes, &[2]).unwrap();
        assert_eq!(deleted.page_count, 1);
        let deleted_doc = Document::load_mem(&deleted.data).unwrap();
        let deleted_p1 = deleted_doc.get_pages()[&1];
        let deleted_dict = deleted_doc.get_dictionary(deleted_p1).unwrap();
        assert!(deleted_dict.has(b"MediaBox"), "{label} delete MediaBox");
        assert!(deleted_dict.has(b"Resources"), "{label} delete Resources");
        let deleted_geom = get_page_geometry(&deleted_doc, 1).unwrap();
        assert_eq!(
            (deleted_geom.media_box.width(), deleted_geom.media_box.height()),
            (expected_w, expected_h),
            "{label} deleted geometry"
        );

        // Reorder [2, 1] (runs strict verify_written)
        let reordered = reorder_browser_pdf_pages(&bytes, &[2, 1]).unwrap();
        assert_eq!(reordered.page_count, 2);
        let reordered_doc = Document::load_mem(&reordered.data).unwrap();
        let reordered_geom = get_page_geometry(&reordered_doc, 2).unwrap();
        assert_eq!(
            (
                reordered_geom.media_box.width(),
                reordered_geom.media_box.height()
            ),
            (expected_w, expected_h),
            "{label} reordered geometry"
        );

        // Note save + reopen parse
        let note_mutations = NativeMutationsFile {
            notes: vec![TextNote {
                create_only: false,
                written_name: Default::default(),
                recovery_data: None,
                page_index: 0,
                stable_key: format!("ws02-{label}"),
                text: format!("Note on {label}"),
                marker_rect: MarkerRect {
                    left: 0.25,
                    top: 0.25,
                    width: 0.05,
                    height: 0.05,
                },
                author: Some("Tester".into()),
                color: Some("#f59e0b".into()),
                created_at: None,
                open: false,
            }],
            ..NativeMutationsFile::default()
        };
        let saved =
            append_native_mutations_to_bytes(&bytes, &note_mutations, "D:20261202100000Z")
                .unwrap();
        let parsed_bytes = annotation_parse_from_source(
            saved.data.as_slice(),
            saved.data.len() as u64,
            1024 * 1024,
        )
        .unwrap();
        let parsed_text = String::from_utf8(parsed_bytes).unwrap();
        let expected_body = format!("Note on {label}");
        assert!(
            parsed_text.lines().any(|line| {
                let row: serde_json::Value = serde_json::from_str(line).unwrap();
                row["entries"].as_array().is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|annot| annot["contents"].as_str() == Some(expected_body.as_str()))
                })
            }),
            "{label} saved note must reopen: {parsed_text}"
        );
    }
}

#[test]
fn precision_collapsed_f32_media_box_does_not_become_letter_while_large_integers_stay_exact() {
    // f32-collapsed fractional box (L-24's case): must NOT silently become US Letter.
    let (mut collapsed, page_id) = create_test_document();
    collapsed.get_dictionary_mut(page_id).unwrap().set(
        "MediaBox",
        vec![
            Object::Real(12_345_678.01_f32),
            Object::Real(12_345_678.01_f32),
            Object::Real(12_345_678.26_f32),
            Object::Real(12_345_678.26_f32),
        ],
    );
    assert!(resolve_inherited_box(&collapsed, page_id, b"MediaBox").is_err());
    assert!(get_page_geometry(&collapsed, 1).is_err());

    // Large integers past f32's 2^24 exact range stay exact in f64.
    let (mut large_int, page_id) = create_test_document();
    large_int.get_dictionary_mut(page_id).unwrap().set(
        "MediaBox",
        vec![
            Object::Integer(16_777_216),
            Object::Integer(16_777_216),
            Object::Integer(16_777_217),
            Object::Integer(16_777_217),
        ],
    );
    let media = resolve_inherited_box(&large_int, page_id, b"MediaBox").unwrap();
    assert_eq!((media.width(), media.height()), (1.0, 1.0));
}

#[test]
fn wrong_parent_resolves_via_traversed_kids_across_geometry_sizes_crop_and_split() {
    let mut doc = Document::with_version("1.7");
    let detached_id = doc.new_object_id();
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let res = dictionary! { "Font" => dictionary! { "F1" => font_id } };
    let c1 = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 11 Tf 10 20 Td (FIRST) Tj ET\n".to_vec(),
    ));
    let c2 = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 11 Tf 10 20 Td (SECOND) Tj ET\n".to_vec(),
    ));
    // Page 1 points /Parent at detached_id (500x220), while root /Pages lists it in /Kids (200x100).
    let p1_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => detached_id,
        "Contents" => c1,
    });
    let p2_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 120.into()],
        "Resources" => res.clone(),
        "Contents" => c2,
    });
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(p1_id), Object::Reference(p2_id)],
            "Count" => 2,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Resources" => res.clone(),
        },
    );
    doc.set_object(
        detached_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
            "MediaBox" => vec![0.into(), 0.into(), 500.into(), 220.into()],
            "Resources" => res,
        },
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);

    // Explicit ancestor stack overrides /Parent directly.
    assert_eq!(
        inherited_owner(&doc, p1_id, b"MediaBox", Some(&[pages_id])).unwrap(),
        Some(pages_id)
    );
    // Without explicit stack, traversed /Kids path wins over detached /Parent.
    assert_eq!(
        inherited_owner(&doc, p1_id, b"MediaBox", None).unwrap(),
        Some(pages_id)
    );

    // Geometry: 200x100
    let geom = get_page_geometry(&doc, 1).unwrap();
    assert_eq!((geom.media_box.width(), geom.media_box.height()), (200.0, 100.0));

    // Sizes: 200x100
    let sizes =
        serde_json::to_value(crate::page_sizes::collect_page_sizes(&doc).unwrap().pages).unwrap();
    assert_eq!(
        (
            sizes[0]["widthPoints"].as_f64().unwrap(),
            sizes[0]["heightPoints"].as_f64().unwrap(),
        ),
        (200.0, 100.0)
    );

    // Crop: margins apply to 200x100, not 500x220
    let mut crop_doc = doc.clone();
    crop_pages(
        &mut crop_doc,
        &[1],
        CropMargins {
            physical: false,
            top: 10.0,
            bottom: 10.0,
            left: 10.0,
            right: 10.0,
        },
    )
    .unwrap();
    assert_eq!(crop_box(&crop_doc, p1_id), vec![10.0, 10.0, 190.0, 90.0]);

    // Split: materialized page dictionary inherits 200x100 and split_pages_bytes succeeds
    let materialized = materialized_page_dictionary(&doc, p1_id).unwrap();
    let mat_media = parse_rect(materialized.get(b"MediaBox").unwrap()).unwrap();
    assert_eq!((mat_media.width(), mat_media.height()), (200.0, 100.0));

    let bytes = save_document_to_bytes(&mut doc.clone()).unwrap();
    let split_instructions = br#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":100}}]}]}"#;
    let split = split_pages_bytes(&bytes, split_instructions).unwrap();
    let split_doc = Document::load_mem(&split.data).unwrap();
    let split_geom = get_page_geometry(&split_doc, 1).unwrap();
    assert_eq!(
        (split_geom.media_box.width(), split_geom.media_box.height()),
        (200.0, 100.0)
    );

    // Fallback to /Parent when there is no catalog tree context.
    let mut no_catalog = Document::with_version("1.7");
    let parent_only = no_catalog.add_object(dictionary! {
        "Type" => "Pages",
        "MediaBox" => vec![0.into(), 0.into(), 333.into(), 444.into()],
    });
    let leaf_only = no_catalog.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => parent_only,
    });
    assert_eq!(
        inherited_owner(&no_catalog, leaf_only, b"MediaBox", None).unwrap(),
        Some(parent_only)
    );
}

#[test]
fn browser_and_incremental_paths_preserve_exact_f64_page_boxes_and_spelling_lifecycle() {
    let mut raw = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let objects: &[(u32, &str)] = &[
        (1, "<< /Type /Catalog /Pages 2 0 R >>"),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        (
            3,
            "<< /Type /Page /Parent 2 0 R /MediaBox [12345678.01 12345678.01 12345678.26 12345678.26] /Resources << >> >>",
        ),
    ];
    let mut offsets = [0usize; 4];
    for &(id, body) in objects {
        offsets[id as usize] = raw.len();
        raw.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let xref = raw.len();
    raw.extend_from_slice(b"xref\n0 4\n0000000000 65535 f \n");
    for &off in offsets.iter().skip(1) {
        raw.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    raw.extend_from_slice(
        format!("trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );

    // Browser geometry + table + sidecar (metadata & full).
    let geom = get_browser_page_geometry_from_bytes(&raw, 1).unwrap();
    assert_eq!(geom.media_box.x1, 12345678.01_f64);
    assert_eq!(geom.media_box.x2, 12345678.26_f64);
    assert_eq!(geom.media_box.width(), 12345678.26_f64 - 12345678.01_f64);

    let table: serde_json::Value =
        serde_json::from_slice(&read_page_geometry_table(raw.as_slice(), raw.len() as u64, false).unwrap())
            .unwrap();
    assert_eq!(table["pages"][0]["xPoints"], 12345678.01_f64);
    assert_eq!(
        table["pages"][0]["widthPoints"],
        12345678.26_f64 - 12345678.01_f64
    );

    for metadata_only in [true, false] {
        let mut chunks = Vec::new();
        crate::page_sizes::write_page_sizes_sidecar_to_sink(raw.as_slice(), raw.len() as u64, metadata_only, |chunk| {
            chunks.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
        let text = String::from_utf8(chunks).unwrap();
        let chunk: serde_json::Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
        assert_eq!(chunk["pages"][0]["xPoints"], 12345678.01_f64);
        assert_eq!(
            chunk["pages"][0]["widthPoints"],
            12345678.26_f64 - 12345678.01_f64
        );
    }

    // Browser crop_pages_to_source + remove_crop_from_pages_to_source.
    let mut cropped = raw.clone();
    crop_pages_to_source(
        raw.as_slice(),
        raw.len() as u64,
        &[1],
        CropMargins {
            top: 0.05,
            bottom: 0.04,
            left: 0.02,
            right: 0.03,
            physical: false,
        },
        |rev| {
            cropped.extend_from_slice(rev);
            Ok(rev.to_vec())
        },
    )
    .unwrap();
    let cropped_geom = get_browser_page_geometry_from_bytes(&cropped, 1).unwrap();
    let crop_box = cropped_geom.crop_box.expect("cropBox should be present");
    assert_eq!(crop_box.x1, 12345678.01_f64 + 0.02_f64);
    assert_eq!(crop_box.y1, 12345678.01_f64 + 0.04_f64);
    assert_eq!(crop_box.x2, 12345678.26_f64 - 0.03_f64);
    assert_eq!(crop_box.y2, 12345678.26_f64 - 0.05_f64);

    let mut uncropped = cropped.clone();
    remove_crop_from_pages_to_source(cropped.as_slice(), cropped.len() as u64, &[1], |rev| {
        uncropped.extend_from_slice(rev);
        Ok(rev.to_vec())
    })
    .unwrap();
    let uncropped_geom = get_browser_page_geometry_from_bytes(&uncropped, 1).unwrap();
    assert!(uncropped_geom.crop_box.is_none());
    assert_eq!(uncropped_geom.media_box.x1, 12345678.01_f64);

    // Browser split_pages_bytes + incremental split_pages_incremental.
    let split_json = br#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":12345678.03,"y":12345678.05,"width":0.2,"height":0.16}}]}]}"#;
    let split = split_pages_bytes(&raw, split_json).unwrap();
    let split_geom = get_browser_page_geometry_from_bytes(&split.data, 1).unwrap();
    assert_eq!(split_geom.media_box.x1, 12345678.03_f64);
    assert_eq!(split_geom.media_box.x2, 12345678.03_f64 + 0.2_f64);

    let (pdf, mut inc) = {
        let mut s = SourcePdf::open_append_base(raw.as_slice(), raw.len() as u64).unwrap();
        let b = s.take_append_base().unwrap();
        (s, b)
    };
    let split_instructions: SplitPagesFile = serde_json::from_slice(split_json).unwrap();
    split_pages_incremental(&mut inc, Some(&pdf as StructuralSource), &split_instructions, &mut |_, _| Ok(())).unwrap();
    inc.new_document.version = inc.get_prev_documents().version.clone();
    let inc_rev = build_incremental_revision(&mut inc).unwrap();
    let mut inc_split = raw.clone();
    inc_split.extend_from_slice(&inc_rev);
    let inc_split_geom = get_browser_page_geometry_from_bytes(&inc_split, 1).unwrap();
    assert_eq!(inc_split_geom.media_box.x1, 12345678.03_f64);
    assert_eq!(inc_split_geom.media_box.x2, 12345678.03_f64 + 0.2_f64);

    // IncrementalDocument spelling lifecycle: advance_verified_revision_bytes + reset_pending_revision
    // when overwriting a real with another real sharing the exact same f32 bits.
    let mut src = SourcePdf::open_append_base(raw.as_slice(), raw.len() as u64).unwrap();
    let mut base = src.take_append_base().unwrap();
    crop_pages_incremental(
        &mut base,
        &[1],
        CropMargins {
            top: 0.05,
            bottom: 0.05,
            left: 0.05,
            right: 0.05,
            physical: false,
        },
    )
    .unwrap();
    let rev1 = build_incremental_revision(&mut base).unwrap();
    base.advance_verified_revision_bytes(&rev1).unwrap();
    assert_eq!(
        resolve_inherited_box(&base, (3, 0), b"CropBox").unwrap().x1,
        12345678.01_f64 + 0.05_f64
    );

    // Second pending crop with different decimal sharing same f32 bits, then reset.
    crop_pages_incremental(
        &mut base,
        &[1],
        CropMargins {
            top: 0.08,
            bottom: 0.08,
            left: 0.08,
            right: 0.08,
            physical: false,
        },
    )
    .unwrap();
    assert_eq!(
        resolve_inherited_box(&base, (3, 0), b"CropBox").unwrap().x1,
        12345678.01_f64 + 0.08_f64
    );
    base.reset_pending_revision().unwrap();
    assert_eq!(
        resolve_inherited_box(&base, (3, 0), b"CropBox").unwrap().x1,
        12345678.01_f64 + 0.05_f64
    );
}

#[test]
fn split_pages_full_preserves_unread_annotation_appearances_without_content_transform() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();

    let add_form = |doc: &mut Document, bbox: [f64; 4], ops: &[u8]| {
        doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![bbox[0].into(), bbox[1].into(), bbox[2].into(), bbox[3].into()],
            },
            ops.to_vec(),
        ))
    };

    let square_ap = add_form(&mut doc, [0.0, 0.0, 38.0, 36.0], b"1 0 0 rg 0 0 38 36 re f");
    let square = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Square",
        "Rect" => vec![32.into(), 64.into(), 70.into(), 100.into()],
        "Contents" => Object::string_literal("visible square"),
        "AP" => dictionary! { "N" => square_ap },
        "P" => page_id,
    });

    let highlight_ap = add_form(&mut doc, [0.0, 0.0, 40.0, 12.0], b"1 1 0 rg 0 0 40 12 re f");
    let highlight = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Highlight",
        "Rect" => vec![80.into(), 64.into(), 120.into(), 76.into()],
        "QuadPoints" => vec![
            80.into(), 76.into(), 120.into(), 76.into(),
            80.into(), 64.into(), 120.into(), 64.into(),
        ],
        "AP" => dictionary! { "N" => highlight_ap },
        "P" => page_id,
    });

    let widget_yes_ap = add_form(
        &mut doc,
        [0.0, 0.0, 14.0, 14.0],
        b"0 0 0 RG 2 7 m 6 3 l 12 11 l S",
    );
    let widget_off_ap = add_form(&mut doc, [0.0, 0.0, 14.0, 14.0], b"");
    let widget = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Btn",
        "T" => Object::string_literal("agree"),
        "AS" => "Yes",
        "V" => "Yes",
        "Rect" => vec![140.into(), 64.into(), 154.into(), 78.into()],
        "AP" => dictionary! {
            "N" => dictionary! {
                "Yes" => widget_yes_ap,
                "Off" => widget_off_ap,
            }
        },
        "P" => page_id,
    });

    let freetext_popup = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
        "Rect" => vec![10.into(), 10.into(), 40.into(), 40.into()],
        "P" => page_id,
    });
    let freetext_ap = add_form(&mut doc, [0.0, 0.0, 10.0, 10.0], b"0 0 1 rg 0 0 10 10 re f");
    let freetext = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![10.into(), 10.into(), 20.into(), 20.into()],
        "Contents" => Object::string_literal("small visible label"),
        "Popup" => freetext_popup,
        "AP" => dictionary! { "N" => freetext_ap },
        "P" => page_id,
    });

    let blank_square_ap = add_form(&mut doc, [0.0, 0.0, 20.0, 20.0], b"");
    let blank_square = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Square",
        "Rect" => vec![160.into(), 10.into(), 180.into(), 30.into()],
        "Contents" => Object::string_literal("blank square"),
        "AP" => dictionary! { "N" => blank_square_ap },
        "P" => page_id,
    });

    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Annots" => vec![
                square.into(),
                highlight.into(),
                widget.into(),
                freetext.into(),
                freetext_popup.into(),
                blank_square.into(),
            ],
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => dictionary! { "Fields" => vec![widget.into()] },
    });
    doc.trailer.set("Root", catalog_id);

    let input = save_document_to_bytes(&mut doc).unwrap();
    let instructions = br#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":200}}]}]}"#;
    let out = split_pages_bytes(&input, instructions).unwrap();
    let out_doc = Document::load_mem(&out.data).unwrap();
    let out_page = out_doc.get_pages()[&1];
    let annots =
        page_annotation_array(&out_doc, out_doc.get_dictionary(out_page).unwrap()).unwrap();

    let inspect_wrapper = |stream_obj: &Object| -> (Vec<u8>, Vec<u8>) {
        let wrapper = out_doc.resolved(stream_obj).unwrap().as_stream().unwrap();
        let source_ref = wrapper
            .dict
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"XObject")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"EVBSourceAppearance")
            .unwrap();
        let source_stream = out_doc.resolved(source_ref).unwrap().as_stream().unwrap();
        (wrapper.content.clone(), source_stream.content.clone())
    };

    let mut checked = 0usize;
    for entry in annots {
        let annot = out_doc.resolved(entry).unwrap().as_dict().unwrap();
        let subtype = out_doc
            .resolved(annot.get(b"Subtype").unwrap())
            .unwrap()
            .as_name()
            .unwrap();
        let contents = annot
            .get(b"Contents")
            .ok()
            .and_then(|value| out_doc.resolved(value).ok())
            .and_then(pdf_string_to_text);
        match (subtype, contents.as_deref()) {
            (b"Square", Some("visible square")) => {
                let ap_n = annot
                    .get(b"AP")
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get(b"N")
                    .unwrap();
                let (wrapper, orig) = inspect_wrapper(ap_n);
                assert!(
                    String::from_utf8_lossy(&wrapper).contains("/EVBSourceAppearance Do"),
                    "visible square wrapper must invoke source form, got {:?}",
                    String::from_utf8_lossy(&wrapper)
                );
                assert_eq!(orig, b"1 0 0 rg 0 0 38 36 re f");
                checked += 1;
            }
            (b"Highlight", _) => {
                let ap_n = annot
                    .get(b"AP")
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get(b"N")
                    .unwrap();
                let (wrapper, orig) = inspect_wrapper(ap_n);
                assert!(
                    String::from_utf8_lossy(&wrapper).contains("/EVBSourceAppearance Do"),
                    "highlight wrapper must invoke source form"
                );
                assert_eq!(orig, b"1 1 0 rg 0 0 40 12 re f");
                checked += 1;
            }
            (b"Widget", _) => {
                let states = annot
                    .get(b"AP")
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get(b"N")
                    .unwrap()
                    .as_dict()
                    .unwrap();
                let (yes_wrapper, yes_orig) = inspect_wrapper(states.get(b"Yes").unwrap());
                assert!(
                    String::from_utf8_lossy(&yes_wrapper).contains("/EVBSourceAppearance Do"),
                    "widget /Yes wrapper must invoke source form"
                );
                assert_eq!(yes_orig, b"0 0 0 RG 2 7 m 6 3 l 12 11 l S");
                let (off_wrapper, _) = inspect_wrapper(states.get(b"Off").unwrap());
                assert!(
                    off_wrapper.is_empty(),
                    "empty /Off appearance must stay blank"
                );
                checked += 1;
            }
            (b"FreeText", Some("small visible label")) => {
                let ap_n = annot
                    .get(b"AP")
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get(b"N")
                    .unwrap();
                let (wrapper, orig) = inspect_wrapper(ap_n);
                assert!(
                    String::from_utf8_lossy(&wrapper).contains("/EVBSourceAppearance Do"),
                    "small visible FreeText must keep /FreeText subtype and invoke source form"
                );
                assert_eq!(orig, b"0 0 1 rg 0 0 10 10 re f");
                checked += 1;
            }
            (b"Square", Some("blank square")) => {
                let ap_n = annot
                    .get(b"AP")
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get(b"N")
                    .unwrap();
                let (wrapper, _) = inspect_wrapper(ap_n);
                assert!(
                    wrapper.is_empty(),
                    "genuinely empty square AP must stay blank"
                );
                checked += 1;
            }
            _ => {}
        }
    }
    assert_eq!(
        checked, 5,
        "all five test annotations must survive with expected subtypes"
    );
}
