#[test]
fn page_rotation_normalization_handles_extreme_pdf_integers() {
    assert_eq!(normalize_page_rotation(i64::MAX), 0);
    assert_eq!(normalize_page_rotation(i64::MIN), 0);
    assert_eq!(normalize_page_rotation(i64::MAX - 277), 90);
    assert_eq!(normalize_page_rotation(i64::MIN + 278), 270);
    assert_eq!(normalize_page_rotation(0), 0);
    assert_eq!(normalize_page_rotation(90), 90);
    assert_eq!(normalize_page_rotation(180), 180);
    assert_eq!(normalize_page_rotation(270), 270);
    assert_eq!(normalize_page_rotation(360), 0);
    assert_eq!(normalize_page_rotation(450), 90);
    assert_eq!(normalize_page_rotation(-90), 270);
    assert_eq!(normalize_page_rotation(-180), 180);
    assert_eq!(normalize_page_rotation(-270), 90);
    assert_eq!(normalize_page_rotation(-360), 0);
    assert_eq!(normalize_page_rotation(45), 0);
    assert_eq!(normalize_page_rotation(-45), 0);
    assert_eq!(normalize_page_rotation(135), 0);
    assert_eq!(normalize_page_rotation(89), 0);
    assert_eq!(normalize_page_rotation(91), 0);
}

#[test]
fn resolve_page_rotation_accepts_integral_quarter_turn_reals_and_defaults_invalid_values_to_zero() {
    let single_page_with_rotate = |leaf_rotate: Option<Object>, parent_rotate: Option<Object>| {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mut page = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        };
        if let Some(rotate) = leaf_rotate {
            page.set("Rotate", rotate);
        }
        let page_id = doc.add_object(page);
        let mut pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        };
        if let Some(rotate) = parent_rotate {
            pages.set("Rotate", rotate);
        }
        doc.set_object(pages_id, pages);
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        (doc, page_id)
    };

    for (value, expected) in [
        (0.0_f32, 0),
        (-0.0_f32, 0),
        (90.0_f32, 90),
        (180.0_f32, 180),
        (270.0_f32, 270),
        (360.0_f32, 0),
        (-90.0_f32, 270),
        (-180.0_f32, 180),
        (-270.0_f32, 90),
        (-360.0_f32, 0),
        (450.0_f32, 90),
        (90.5_f32, 0),
        (-90.25_f32, 0),
        (45.0_f32, 0),
        (-45.0_f32, 0),
        (135.0_f32, 0),
        (f32::NAN, 0),
        (f32::INFINITY, 0),
        (f32::NEG_INFINITY, 0),
        (f32::MAX, 0),
        (f32::MIN, 0),
        (1e30_f32, 0),
        (-1e30_f32, 0),
    ] {
        let (doc, page_id) = single_page_with_rotate(Some(Object::Real(value)), None);
        assert_eq!(
            resolve_page_rotation(&doc, page_id).unwrap(),
            expected,
            "unexpected rotation for Real({value:?})"
        );
    }

    // Indirect Real rotation and inherited Real rotation.
    let (mut doc, page_id) = single_page_with_rotate(None, None);
    let rotate_id = doc.add_object(Object::Real(90.0));
    doc.get_dictionary_mut(page_id)
        .unwrap()
        .set("Rotate", Object::Reference(rotate_id));
    assert_eq!(resolve_page_rotation(&doc, page_id).unwrap(), 90);

    let (doc, page_id) = single_page_with_rotate(Some(Object::Null), Some(Object::Real(270.0)));
    assert_eq!(resolve_page_rotation(&doc, page_id).unwrap(), 270);

    // Missing /Rotate defaults to 0.
    let (doc, page_id) = single_page_with_rotate(None, None);
    assert_eq!(resolve_page_rotation(&doc, page_id).unwrap(), 0);

    // Wrong-typed leaf /Rotate shadows ancestor rotation and reads as 0.
    for bad in [
        Object::Name(b"90".to_vec()),
        Object::string_literal("90"),
        Object::Boolean(true),
        Object::Array(vec![Object::Integer(90)]),
        Object::Dictionary(dictionary! {}),
    ] {
        let (doc, page_id) = single_page_with_rotate(Some(bad.clone()), Some(Object::Integer(90)));
        assert_eq!(
            resolve_page_rotation(&doc, page_id).unwrap(),
            0,
            "wrong-typed Rotate {bad:?} should resolve to 0"
        );
    }
}

#[test]
fn rotating_real_and_non_quarter_turn_source_pages_writes_normalized_integers() {
    let build_pdf = |rotate: Object| {
        let mut source = Document::with_version("1.7");
        let pages_id = source.new_object_id();
        let page_id = source.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Rotate" => rotate,
        });
        source.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            },
        );
        let catalog_id = source.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        source.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        source.save_to(&mut bytes).unwrap();
        bytes
    };

    let mutations =
        read_native_mutations_bytes(br#"{"pageRotations":[{"pageIndex":0,"angle":90}]}"#).unwrap();

    for (source_rotate, expected_after) in [(Object::Real(90.0), 180), (Object::Integer(45), 90)] {
        let input = build_pdf(source_rotate);
        let output = append_native_mutations_to_bytes(&input, &mutations, "D:20261202000000Z")
            .expect("rotation should succeed on Real and non-multiple-of-90 source /Rotate");
        let rotated = Document::load_mem(&output.data).unwrap();
        let page_id = rotated.get_pages()[&1];
        assert_eq!(
            rotated
                .get_dictionary(page_id)
                .unwrap()
                .get(b"Rotate")
                .unwrap()
                .as_i64()
                .unwrap(),
            expected_after
        );
        assert_eq!(
            resolve_page_rotation(&rotated, page_id).unwrap(),
            expected_after
        );
    }
}

#[test]
fn print_layout_keeps_non_multiple_of_90_rotate_page_upright() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(
        Dictionary::new(),
        b"0 0 1 rg 10 20 80 30 re f".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Rotate" => 45,
        "Resources" => dictionary! {},
        "Contents" => content_id,
    });
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    build_print_layout(
        &mut doc,
        Some(&[1]),
        PrintViewMode::Single,
        PrintOrientation::Auto,
    )
    .unwrap();

    let sheet_id = doc.get_pages()[&1];
    let sheet_geometry = get_page_geometry(&doc, 1).unwrap();
    assert!(
        sheet_geometry.media_box.width() > sheet_geometry.media_box.height(),
        "200x100 page with /Rotate 45 must compose upright onto a landscape sheet, got {}x{}",
        sheet_geometry.media_box.width(),
        sheet_geometry.media_box.height()
    );
    let content = doc.get_page_content(sheet_id);
    let ops = lopdf::content::Content::decode(&content).unwrap().operations;
    let cm = ops
        .iter()
        .find(|op| op.operator == "cm")
        .expect("sheet content must place the page form with cm");
    let matrix: Vec<f64> = cm
        .operands
        .iter()
        .map(|operand| object_to_f64(operand).unwrap())
        .collect();
    assert_eq!(matrix.len(), 6);
    assert!(matrix[0] > 0.0, "expected positive x scale, got {matrix:?}");
    assert_eq!(matrix[1], 0.0, "expected zero shear b, got {matrix:?}");
    assert_eq!(matrix[2], 0.0, "expected zero shear c, got {matrix:?}");
    assert!(matrix[3] > 0.0, "expected positive y scale, got {matrix:?}");
}

#[test]
fn large_integer_page_boxes_read_without_f32_precision_loss() {
    for (x1, y1, x2, y2) in [
        (
            16_777_216_i64,
            16_777_216_i64,
            16_777_217_i64,
            16_777_217_i64,
        ),
        (
            1_000_000_000_000_i64,
            1_000_000_000_000_i64,
            1_000_000_000_001_i64,
            1_000_000_000_001_i64,
        ),
    ] {
        assert_eq!(object_to_f64(&Object::Integer(x1)).unwrap(), x1 as f64);
        assert_eq!(object_to_f64(&Object::Integer(x2)).unwrap(), x2 as f64);
        assert_eq!(
            object_to_f64(&Object::Integer(x2)).unwrap()
                - object_to_f64(&Object::Integer(x1)).unwrap(),
            1.0
        );

        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![
                Object::Integer(x1),
                Object::Integer(y1),
                Object::Integer(x2),
                Object::Integer(y2),
            ],
        });
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let geometry = get_page_geometry(&doc, 1).unwrap();
        assert_eq!(geometry.media_box.x1, x1 as f64);
        assert_eq!(geometry.media_box.y1, y1 as f64);
        assert_eq!(geometry.media_box.x2, x2 as f64);
        assert_eq!(geometry.media_box.y2, y2 as f64);
        assert_eq!(geometry.media_box.width(), 1.0);
        assert_eq!(geometry.media_box.height(), 1.0);
    }

    assert!(object_to_f64(&Object::Real(f32::NAN)).is_err());
    assert!(object_to_f64(&Object::Real(f32::INFINITY)).is_err());
    assert!(object_to_f64(&Object::Name(b"NotANumber".to_vec())).is_err());
}

#[test]
fn incremental_rotation_normalizes_inherited_values_and_keeps_other_metadata() {
    let mut source = Document::with_version("1.7");
    let pages_id = source.new_object_id();
    let first_page_id = source.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
    });
    let second_page_id = source.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Rotate" => 90,
    });
    source.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(first_page_id), Object::Reference(second_page_id)],
            "Count" => 2,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Rotate" => 270,
        },
    );
    let catalog_id = source.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    source.trailer.set("Root", catalog_id);
    set_page_labels(
        &mut source,
        &PageLabelsMutation {
            total_pages: 2,
            ranges: vec![PageLabelRange {
                start_page: 1,
                style: Some("D".to_string()),
                prefix: "sheet-".to_string(),
                start_number: 1,
            }],
        },
        false,
    )
    .unwrap();
    set_bookmarks(
        &mut source,
        &BookmarksMutation {
            total_pages: 2,
            untitled_label: "Untitled".to_string(),
            items: vec![BookmarkEntry {
                title: "First page".to_string(),
                page_index: Some(0),
                page_y_ratio: None,
                named_dest: None,
                original_destination: None,
                original_action: None,
                original_named_dest: None,
                bold: false,
                italic: false,
                color: None,
                items: Vec::new(),
            }],
        },
        None,
    )
    .unwrap();
    let original_catalog = source.catalog().unwrap();
    let original_page_labels = original_catalog.get(b"PageLabels").unwrap().clone();
    let original_outlines = original_catalog.get(b"Outlines").unwrap().clone();
    let mut input = Vec::new();
    source.save_to(&mut input).unwrap();

    let mutations =
        read_native_mutations_bytes(br#"{"pageRotations":[{"pageIndex":0,"angle":90}]}"#).unwrap();
    let output = append_native_mutations_to_bytes(&input, &mutations, "D:20260923000000Z")
        .expect("rotation should write an incremental revision");
    let rotated = Document::load_mem(&output.data).unwrap();
    let pages = PageTreeResolver::new(&rotated).unwrap();
    let first_page_id = pages.page_id(&rotated, 1).unwrap();
    let second_page_id = pages.page_id(&rotated, 2).unwrap();

    assert_eq!(resolve_page_rotation(&rotated, first_page_id).unwrap(), 0);
    assert_eq!(
        rotated
            .get_dictionary(first_page_id)
            .unwrap()
            .get(b"Rotate")
            .unwrap()
            .as_i64()
            .unwrap(),
        0,
        "inherited rotation should be materialized on the selected leaf"
    );
    assert_eq!(resolve_page_rotation(&rotated, second_page_id).unwrap(), 90);
    let rotated_catalog = rotated.catalog().unwrap();
    assert_eq!(
        rotated_catalog.get(b"PageLabels").unwrap(),
        &original_page_labels
    );
    assert_eq!(
        rotated_catalog.get(b"Outlines").unwrap(),
        &original_outlines
    );
    assert_eq!(output.page_count, 2);
    assert!(output.data.len() - input.len() < 16 * 1024);
}

#[test]
fn native_rotation_payload_rejects_non_quarter_turn_angles() {
    let error =
        match read_native_mutations_bytes(br#"{"pageRotations":[{"pageIndex":0,"angle":45}]}"#) {
            Ok(_) => panic!("rotation increments must be valid quarter turns"),
            Err(error) => error,
        };

    assert!(error.to_string().contains("90, 180, or 270"));

    let duplicate = match read_native_mutations_bytes(
        br#"{"pageRotations":[{"pageIndex":0,"angle":90},{"pageIndex":0,"angle":270}]}"#,
    ) {
        Ok(_) => panic!("a page must occur at most once in a rotation mutation"),
        Err(error) => error,
    };
    assert!(duplicate.to_string().contains("duplicate page index"));
}

#[test]
fn browser_geometry_preserves_signed_bytes_across_successive_revisions() {
    let input = include_bytes!("../../../../tests/fixtures/electron/pdf-preservation/signed.pdf");
    let signature_objects = |document: &Document| {
        document
            .objects
            .values()
            .filter_map(|object| {
                let dict = object.as_dict().ok()?;
                Some((
                    dict.get(b"ByteRange").ok()?.clone(),
                    dict.get(b"Contents").ok()?.clone(),
                ))
            })
            .collect::<Vec<_>>()
    };
    let original = Document::load_mem(input).unwrap();
    let signatures = signature_objects(&original);
    assert_eq!(signatures.len(), 1);
    let margins = CropMargins {
        physical: false,
        top: 4.0,
        bottom: 6.0,
        left: 8.0,
        right: 10.0,
    };
    let rotate = NativeMutationsFile {
        page_rotations: vec![PageRotationMutation {
            page_index: 0,
            angle: 90,
        }],
        ..NativeMutationsFile::default()
    };
    let crop = NativeMutationsFile {
        page_crops: vec![PageCropMutation {
            page_index: 0,
            top: margins.top,
            bottom: margins.bottom,
            left: margins.left,
            right: margins.right,
            physical: margins.physical,
        }],
        ..NativeMutationsFile::default()
    };
    let remove_crop = NativeMutationsFile {
        page_crop_removals: vec![0],
        ..NativeMutationsFile::default()
    };
    let independent = [
        append_native_mutations_to_bytes(input, &rotate, "D:20260923000000Z").unwrap(),
        append_native_mutations_to_bytes(input, &crop, "D:20260923000000Z").unwrap(),
        append_native_mutations_to_bytes(input, &remove_crop, "D:20260923000000Z").unwrap(),
    ];
    for result in independent {
        assert!(
            result.data.starts_with(input),
            "whole signed revision must be retained"
        );
        assert_eq!(
            signature_objects(&Document::load_mem(&result.data).unwrap()),
            signatures
        );
    }
    let rotated = append_native_mutations_to_bytes(input, &rotate, "D:20260923000000Z").unwrap();
    let cropped =
        append_native_mutations_to_bytes(&rotated.data, &crop, "D:20260923000000Z").unwrap();
    let restored =
        append_native_mutations_to_bytes(&cropped.data, &remove_crop, "D:20260923000000Z").unwrap();
    assert!(cropped.data.starts_with(&rotated.data));
    assert!(restored.data.starts_with(&cropped.data));
    let output = Document::load_mem(&restored.data).unwrap();
    let page = output.get_pages()[&1];
    assert_eq!(resolve_page_rotation(&output, page).unwrap(), 90);
    assert_eq!(signature_objects(&output), signatures);
}
