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
    let ops = lopdf::content::Content::decode_strict(&content).unwrap().operations;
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
            source: None,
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

#[test]
fn resolve_poppler_page_rotation_matches_poppler_26_02_semantics_across_all_nine_cases_and_edge_cases()
{
    let build_nested_page =
        |grandparent: Option<Object>, parent: Option<Object>, leaf: Option<Object>| {
            let mut doc = Document::with_version("1.7");
            let root_id = doc.new_object_id();
            let mid_id = doc.new_object_id();
            let mut page = dictionary! {
                "Type" => "Page",
                "Parent" => mid_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            };
            if let Some(rot) = leaf {
                page.set("Rotate", rot);
            }
            let page_id = doc.add_object(page);
            let mut mid = dictionary! {
                "Type" => "Pages",
                "Parent" => root_id,
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            };
            if let Some(rot) = parent {
                mid.set("Rotate", rot);
            }
            doc.set_object(mid_id, mid);
            let mut root = dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(mid_id)],
                "Count" => 1,
            };
            if let Some(rot) = grandparent {
                root.set("Rotate", rot);
            }
            doc.set_object(root_id, root);
            let catalog_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => root_id,
            });
            doc.trailer.set("Root", catalog_id);
            (doc, page_id)
        };

    // 5 mismatching cases from W05 ledger + 4 agreeing controls.
    type RotationCase = (
        &'static str,
        Option<Object>,
        Option<Object>,
        Option<Object>,
        i64,
        Option<i64>,
    );
    let mismatch_and_control_cases: Vec<RotationCase> = vec![
        // 1. Direct Real 90
        ("direct Real 90", None, None, Some(Object::Real(90.0)), 90, Some(0)),
        // 2. Direct Real 0 over inherited int 90
        ("direct Real 0 over int 90", None, Some(Object::Integer(90)), Some(Object::Real(0.0)), 0, Some(90)),
        // 3. Inherited Real -90 below int 90
        ("inherited Real -90 below int 90", Some(Object::Integer(90)), Some(Object::Real(-90.0)), None, 270, Some(90)),
        // 5. Real 45 over inherited int 90
        ("Real 45 over int 90", None, Some(Object::Integer(90)), Some(Object::Real(45.0)), 0, Some(90)),
        // 6. Control: inherited int 90
        ("control inherited int 90", None, Some(Object::Integer(90)), None, 90, Some(90)),
        // 8. Control: int 0 overriding parent int 90
        ("control int 0 over int 90", None, Some(Object::Integer(90)), Some(Object::Integer(0)), 0, Some(0)),
        // 9. Control: Real 0 with no inherited rotation
        ("control Real 0 alone", None, None, Some(Object::Real(0.0)), 0, Some(0)),
        // Negative & wrapped quarter turns
        ("int -90", None, None, Some(Object::Integer(-90)), 270, Some(270)),
        ("int -450", None, None, Some(Object::Integer(-450)), 270, Some(270)),
        ("int 450", None, None, Some(Object::Integer(450)), 90, Some(90)),
        ("int 720 over int 90", None, Some(Object::Integer(90)), Some(Object::Integer(720)), 0, Some(0)),
        // Non-quarter-turn int overrides inherited int 90 to 0 in both EVB and Poppler
        ("int 45 over int 90", None, Some(Object::Integer(90)), Some(Object::Integer(45)), 0, Some(0)),
        ("int -45 over int 90", None, Some(Object::Integer(90)), Some(Object::Integer(-45)), 0, Some(0)),
        // 32-bit signed int boundary: i32::MAX+1 and i32::MIN-1 are not Poppler objInt
        ("i32::MAX+1 over int 90", None, Some(Object::Integer(90)), Some(Object::Integer(i64::from(i32::MAX) + 1)), 0, Some(90)),
        ("i32::MIN-1 over int 90", None, Some(Object::Integer(90)), Some(Object::Integer(i64::from(i32::MIN) - 1)), 0, Some(90)),
        ("i32::MIN over int 90", None, Some(Object::Integer(90)), Some(Object::Integer(i64::from(i32::MIN))), 0, Some(0)),
        ("i32 multiple of 90 (2147483430)", None, None, Some(Object::Integer(2_147_483_430)), 270, Some(270)),
        ("negative i32 multiple of 90 (-2147483610)", None, None, Some(Object::Integer(-2_147_483_610)), 270, Some(270)),
        // Non-numeric /Rotate over inherited int 90: EVB shadows to 0, Poppler ignores & keeps 90
        ("Name /90 over int 90", None, Some(Object::Integer(90)), Some(Object::Name(b"90".to_vec())), 0, Some(90)),
        ("String (90) over int 90", None, Some(Object::Integer(90)), Some(Object::string_literal("90")), 0, Some(90)),
        ("Null over int 90", None, Some(Object::Integer(90)), Some(Object::Null), 90, Some(90)),
    ];

    for (label, gp, p, leaf, expected_evb, expected_poppler) in mismatch_and_control_cases {
        let (doc, page_id) = build_nested_page(gp, p, leaf);
        assert_eq!(
            resolve_page_rotation(&doc, page_id).unwrap(),
            expected_evb,
            "EVB rotation mismatch for {label}"
        );
        assert_eq!(
            resolve_poppler_page_rotation(&doc, page_id, None),
            expected_poppler,
            "Poppler rotation mismatch for {label}"
        );
        // Also verify sidecar streaming emits the exact same pair.
        let mut bytes = Vec::new();
        let mut doc_clone = doc;
        doc_clone.save_to(&mut bytes).unwrap();
        let len = bytes.len() as u64;
        let mut sidecar = Vec::new();
        crate::page_sizes::write_page_sizes_sidecar_to_sink(bytes.as_slice(), len, true, |chunk| {
            sidecar.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
        let sidecar_text = String::from_utf8(sidecar).unwrap();
        let chunk_line: serde_json::Value =
            serde_json::from_str(sidecar_text.lines().nth(1).unwrap()).unwrap();
        let entry = &chunk_line["pages"][0];
        assert_eq!(entry["rotation"].as_i64(), Some(expected_evb), "sidecar EVB rotation for {label}");
        assert_eq!(
            entry["popplerRotation"].as_i64(),
            expected_poppler,
            "sidecar Poppler rotation for {label}"
        );
    }

    // 4. Indirect Real 270 -> EVB 270, Poppler 0
    {
        let (mut doc, page_id) = build_nested_page(None, None, None);
        let rot_id = doc.add_object(Object::Real(270.0));
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("Rotate", Object::Reference(rot_id));
        assert_eq!(resolve_page_rotation(&doc, page_id).unwrap(), 270);
        assert_eq!(resolve_poppler_page_rotation(&doc, page_id, None), Some(0));
    }

    // 7. Control: Indirect int 270 -> EVB 270, Poppler 270
    {
        let (mut doc, page_id) = build_nested_page(None, None, None);
        let rot_id = doc.add_object(Object::Integer(270));
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("Rotate", Object::Reference(rot_id));
        assert_eq!(resolve_page_rotation(&doc, page_id).unwrap(), 270);
        assert_eq!(resolve_poppler_page_rotation(&doc, page_id, None), Some(270));
    }

    // Dangling indirect /Rotate reference -> unknown (None)
    {
        let (doc, page_id) =
            build_nested_page(None, Some(Object::Integer(90)), Some(Object::Reference((999, 0))));
        assert_eq!(resolve_poppler_page_rotation(&doc, page_id, None), None);
    }

    // Ambiguous page ancestry (same leaf page referenced under two /Pages nodes) -> unknown (None)
    {
        let mut doc = Document::with_version("1.7");
        let root_id = doc.new_object_id();
        let left_id = doc.new_object_id();
        let right_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => left_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        });
        doc.set_object(
            left_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => root_id,
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
                "Rotate" => 90,
            },
        );
        doc.set_object(
            right_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => root_id,
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
                "Rotate" => 270,
            },
        );
        doc.set_object(
            root_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(left_id), Object::Reference(right_id)],
                "Count" => 2,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_id,
        });
        doc.trailer.set("Root", catalog_id);
        assert_eq!(resolve_poppler_page_rotation(&doc, page_id, None), None);
    }
}

#[test]
fn incremental_rotation_refreshes_changing_id_for_classic_and_xref_stream_and_preserves_noop() {
    let source_id0 = vec![0x00, 0x12, 0x34, 0x80, 0xff, 0x55];
    let source_id1 = vec![0x99; 16];

    let build_pdf = |xref_stream: bool, trailer_id: Option<Object>| {
        let mut doc = Document::with_version(if xref_stream { "1.5" } else { "1.4" });
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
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
        if let Some(id) = trailer_id {
            doc.trailer.set("ID", id);
        }
        let mut bytes = Vec::new();
        if xref_stream {
            doc.save_with_options(
                &mut bytes,
                lopdf::SaveOptions::builder().use_object_streams(true).build(),
            )
            .unwrap();
        } else {
            write_document(
                &doc,
                |_| None::<(&&[u8], u64, u64)>,
                |_, _, _| None,
                &mut bytes,
            )
            .unwrap();
        }
        bytes
    };

    let rotate_90 =
        read_native_mutations_bytes(br#"{"pageRotations":[{"pageIndex":0,"angle":90}]}"#).unwrap();
    let noop_mutations = NativeMutationsFile::default();

    for (label, xref_stream) in [("classic", false), ("xref-stream", true)] {
        let input = build_pdf(
            xref_stream,
            Some(Object::Array(vec![
                Object::String(source_id0.clone(), StringFormat::Literal),
                Object::String(source_id1.clone(), StringFormat::Hexadecimal),
            ])),
        );
        assert_eq!(
            find_bytes(&input, b"/Type/XRef").is_some(),
            xref_stream,
            "{label}: fixture xref kind"
        );
        // No-op leaves bytes and trailer untouched.
        let noop = append_native_mutations_to_bytes(&input, &noop_mutations, "D:20261202000000Z")
            .unwrap();
        assert_eq!(noop.data, input, "{label}: no-op must not append or mint ID");
        let mut inc = SourcePdf::open_append_base(input.as_slice(), input.len() as u64)
            .unwrap()
            .take_append_base()
            .unwrap();
        let before_id = inc.new_document.trailer.get(b"ID").unwrap().clone();
        assert!(build_incremental_revision(&mut inc).unwrap().is_empty());
        assert_eq!(inc.new_document.trailer.get(b"ID").unwrap(), &before_id);

        // First real rotation preserves earlier bytes as an exact prefix, keeps ID[0], refreshes ID[1].
        let rev1 =
            append_native_mutations_to_bytes(&input, &rotate_90, "D:20261202000000Z").unwrap();
        assert!(
            rev1.data.starts_with(&input),
            "{label}: first rotation must preserve input prefix"
        );
        let doc1 = Document::load_mem(&rev1.data).unwrap();
        let (id0_1, id1_1) = assert_hex_trailer_id_pair(&doc1);
        assert_eq!(id0_1, source_id0, "{label}: first rotation keeps ID[0]");
        assert_ne!(id1_1, source_id1, "{label}: first rotation refreshes ID[1]");

        // Second real rotation preserves earlier bytes as an exact prefix, keeps ID[0], mints new ID[1].
        let rev2 =
            append_native_mutations_to_bytes(&rev1.data, &rotate_90, "D:20261202000000Z").unwrap();
        assert!(
            rev2.data.starts_with(&rev1.data),
            "{label}: second rotation must preserve first revision prefix"
        );
        let doc2 = Document::load_mem(&rev2.data).unwrap();
        let (id0_2, id1_2) = assert_hex_trailer_id_pair(&doc2);
        assert_eq!(id0_2, source_id0, "{label}: second rotation keeps ID[0]");
        assert_ne!(id1_2, id1_1, "{label}: second rotation refreshes ID[1]");
    }

    // Missing source /ID initializes an equal 16-byte pair on first edit, then keeps ID[0] on next edit.
    let no_id_input = build_pdf(false, None);
    let rev1 =
        append_native_mutations_to_bytes(&no_id_input, &rotate_90, "D:20261202000000Z").unwrap();
    assert!(rev1.data.starts_with(&no_id_input));
    let (init0, init1) = assert_hex_trailer_id_pair(&Document::load_mem(&rev1.data).unwrap());
    assert_eq!(init0.len(), 16);
    assert_eq!(init0, init1);
    let rev2 =
        append_native_mutations_to_bytes(&rev1.data, &rotate_90, "D:20261202000000Z").unwrap();
    assert!(rev2.data.starts_with(&rev1.data));
    let (next0, next1) = assert_hex_trailer_id_pair(&Document::load_mem(&rev2.data).unwrap());
    assert_eq!(next0, init0);
    assert_ne!(next1, init1);
}

#[test]
fn targeted_rotate_and_crop_preserve_indirect_trailer_id_and_indirect_first_element() {
    let expected_id0 = vec![0x00, 0xff, 0x01, 0xaa];
    let old_id1 = vec![0x98, 0x76, 0x54];
    let rotate_90 =
        read_native_mutations_bytes(br#"{"pageRotations":[{"pageIndex":0,"angle":90}]}"#).unwrap();
    let margins = CropMargins {
        top: 10.0,
        bottom: 10.0,
        left: 10.0,
        right: 10.0,
        physical: false,
    };

    for (label, indirect_element) in [("indirect-array", false), ("indirect-first-element", true)] {
        let mut doc = Document::with_version("1.4");
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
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
        let id_entry = if indirect_element {
            let elem_id = doc.add_object(Object::String(
                expected_id0.clone(),
                StringFormat::Hexadecimal,
            ));
            Object::Array(vec![
                Object::Reference(elem_id),
                Object::String(old_id1.clone(), StringFormat::Hexadecimal),
            ])
        } else {
            let arr_id = doc.add_object(Object::Array(vec![
                Object::String(expected_id0.clone(), StringFormat::Hexadecimal),
                Object::String(old_id1.clone(), StringFormat::Hexadecimal),
            ]));
            Object::Reference(arr_id)
        };
        doc.trailer.set("ID", id_entry);
        let mut input = Vec::new();
        write_document(
            &doc,
            |_| None::<(&&[u8], u64, u64)>,
            |_, _, _| None,
            &mut input,
        )
        .unwrap();

        // Targeted 90-degree rotation preserves indirect ID[0] and refreshes ID[1].
        let rotated =
            append_native_mutations_to_bytes(&input, &rotate_90, "D:20261203000000Z").unwrap();
        assert!(rotated.data.starts_with(&input), "{label}: rotate prefix");
        let rotated_doc = Document::load_mem(&rotated.data).unwrap();
        let (rot_id0, rot_id1) = assert_hex_trailer_id_pair(&rotated_doc);
        assert_eq!(rot_id0, expected_id0, "{label}: rotate preserves ID[0]");
        assert_ne!(rot_id1, old_id1, "{label}: rotate refreshes ID[1]");
        assert_ne!(rot_id1, expected_id0, "{label}: rotate ID[1] != ID[0]");
        assert_eq!(
            resolve_page_rotation(&rotated_doc, rotated_doc.get_pages()[&1]).unwrap(),
            90
        );

        // Targeted crop_pages_to_source preserves indirect ID[0] and refreshes ID[1].
        let mut cropped = input.clone();
        crop_pages_to_source(
            input.as_slice(),
            input.len() as u64,
            &[1],
            margins,
            |revision| {
                cropped.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap();
        assert!(cropped.starts_with(&input), "{label}: crop prefix");
        let cropped_doc = Document::load_mem(&cropped).unwrap();
        let (crop_id0, crop_id1) = assert_hex_trailer_id_pair(&cropped_doc);
        assert_eq!(crop_id0, expected_id0, "{label}: crop preserves ID[0]");
        assert_ne!(crop_id1, old_id1, "{label}: crop refreshes ID[1]");
        assert_ne!(crop_id1, expected_id0, "{label}: crop ID[1] != ID[0]");
    }
}

#[test]
fn overlay_text_commit_preserves_permanent_id_and_refreshes_changing_id_without_rebind_append() {
    let expected_id0 = vec![0x00, 0xff, 0x01, 0xaa];
    let old_id1 = vec![0x98, 0x76, 0x54];
    let target_bytes = build_labeled_pages_pdf(
        &["ScanRaster"],
        Some(Object::Array(vec![
            Object::String(expected_id0.clone(), StringFormat::Hexadecimal),
            Object::String(old_id1.clone(), StringFormat::Hexadecimal),
        ])),
    );
    let source_bytes = build_labeled_pages_pdf(&["OverlayVisibleWord"], None);
    let instructions_json = br#"{"pages":[{"sourcePageIndex":0,"outputPageIndex":0,"matrix":[1,0,0,1,0,0]}]}"#;

    // 1. WASM/bytes overlay path (no navigation rebind append).
    let wasm_out = overlay_text_bytes(&target_bytes, &source_bytes, instructions_json).unwrap();
    let wasm_doc = Document::load_mem(&wasm_out.data).unwrap();
    let (wasm_id0, wasm_id1) = assert_hex_trailer_id_pair(&wasm_doc);
    assert_eq!(wasm_id0, expected_id0);
    assert_ne!(wasm_id1, old_id1);
    assert_ne!(wasm_id1, expected_id0);
    assert!(page_content_strings(&wasm_doc)[0].contains("OverlayVisibleWord"));

    // 2. Native path overlay commit (no navigation rebind append).
    let target_path = temp_pdf_path("overlay-id-target");
    let source_path = temp_pdf_path("overlay-id-source");
    let output_path = temp_pdf_path("overlay-id-output");
    write(&target_path, &target_bytes).unwrap();
    write(&source_path, &source_bytes).unwrap();
    let parsed: TextLayerFile =
        parse_json_sidecar_bytes(instructions_json, "text-layer instructions").unwrap();
    write_overlay_text_layers_path(&target_path, &source_path, &output_path, &parsed).unwrap();
    let native_doc = Document::load_mem(&read(&output_path).unwrap()).unwrap();
    let (native_id0, native_id1) = assert_hex_trailer_id_pair(&native_doc);
    assert_eq!(native_id0, expected_id0);
    assert_ne!(native_id1, old_id1);
    assert_ne!(native_id1, expected_id0);
    assert_ne!(native_id1, wasm_id1);
    assert!(page_content_strings(&native_doc)[0].contains("OverlayVisibleWord"));

    let _ = remove_file(&target_path);
    let _ = remove_file(&source_path);
    let _ = remove_file(&output_path);
}
