fn recovery_save(mut document: Document, mutations: &NativeMutationsFile, append: bool) -> Document {
    let modified = "D:20260908120000Z";
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    let mut saved = if append {
        let input = temp_pdf_path("recovery-input");
        let output = temp_pdf_path("recovery-output");
        write(&input, &bytes).unwrap();
        write(&output, &bytes).unwrap();
        append_native_mutations(&input, &output, mutations, modified).unwrap();
        let saved = Document::load(&output).unwrap();
        remove_file(input).unwrap();
        remove_file(output).unwrap();
        saved
    } else {
        let mut loaded = Document::load_mem(&bytes).unwrap();
        apply_native_mutations(&mut loaded, mutations, modified).unwrap();
        validate_appended_revision_postconditions(&loaded, mutations, modified).unwrap();
        loaded
    };
    let mut bytes = Vec::new();
    saved.save_to(&mut bytes).unwrap();
    let loaded = Document::load_mem(&bytes).unwrap();
    validate_appended_revision_postconditions(&loaded, mutations, modified).unwrap();
    loaded
}

#[test]
fn saved_deleted_stamp_recreates_after_hard_parse_in_both_writers() {
    let _cleanup = PlacedImageTestCleanup;
    for append in [false, true] {
        let (document, page) = create_test_document();
        let mut image = placed_jpeg_mutation();
        let key = "recovery-stamp".to_string();
        image.stable_key = Some(key.clone());
        image.rotation_degrees = Some(0.0);
        image.author = Some("Image author Հայ".to_string());
        let mut document = recovery_save(document, &NativeMutationsFile { placed_images: vec![image], ..Default::default() }, append);
        let parsed = collect_parsed_annotations(&document, "").unwrap();
        let stamp = parsed.iter().find_map(|entry| match entry { PdfAnnotationParseEntry::Stamp(value) => Some(value.clone()), _ => None }).unwrap();
        document = recovery_save(document, &NativeMutationsFile { deletes: vec![AnnotationDelete {
            page_index: 0, object_number: Some(stamp.object_number as u32), generation_number: Some(stamp.generation_number as u16), stable_key: Some(key.clone()), created_at: None,
        }], ..Default::default() }, append);
        assert!(collect_parsed_annotations(&document, "").unwrap().is_empty());
        let restore: PlacedImageGeometryUpdate = serde_json::from_value(serde_json::json!({
            "pageIndex": 0, "stableKey": key, "sourceImage": stamp.image, "author": stamp.author,
            "x": 0.2, "y": 0.3, "width": 0.3, "height": 0.2, "rotationDegrees": 90,
        })).unwrap();
        let mutations = NativeMutationsFile { placed_image_geometry_updates: vec![restore], ..Default::default() };
        document = recovery_save(document, &mutations, append);
        let parsed = collect_parsed_annotations(&document, "").unwrap();
        let restored = parsed.iter().find_map(|entry| match entry { PdfAnnotationParseEntry::Stamp(value) => Some(value), _ => None }).unwrap();
        assert_ne!(restored.object_number, stamp.object_number);
        assert_eq!(restored.image.sha256, stamp.image.sha256);
        assert_eq!(restored.rotation, 90.0);
        assert_eq!(restored.author.as_deref(), Some("Image author Հայ"));
        let new_ref = (restored.object_number as u32, restored.generation_number as u16);
        let (appearance, _) = placed_image_appearance_refs(&document, new_ref).unwrap();
        document.get_object_mut(appearance).unwrap().as_stream_mut().unwrap().content = b"q Q".to_vec();
        assert!(validate_appended_revision_postconditions(&document, &mutations, "D:20260908120000Z").is_err());
        assert_eq!(get_page_annots(&document, page).unwrap().len(), 1);
    }
}

#[test]
fn saved_deleted_note_restores_nested_read_only_replies_in_both_writers() {
    // A graph an earlier release captured has no page offsets: its thread
    // returns to the note's page, as that release restored it.
    for (append, malformed_name, earlier_release) in [false, true].into_iter().flat_map(|append| {
        [(None, false), (Some("reply-one"), false), (Some("reply-two"), false), (None, true)].map(|(name, earlier)| (append, name, earlier))
    }) {
        let (document, page) = create_test_document();
        let note = binding_note();
        let mut document = recovery_save(document, &NativeMutationsFile { notes: vec![note], ..Default::default() }, append);
        let root = get_page_annots(&document, page).unwrap().into_iter().filter_map(|object| object.as_reference().ok()).find(|id| annotation_subtype(document.get_dictionary(*id).unwrap()) == "text").unwrap();
        let reply = document.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "IRT" => root, "P" => page,
            "NM" => Object::string_literal("reply-one"), "Contents" => Object::string_literal("original reply"),
            "T" => Object::string_literal("First author"), "Rect" => vec![10.into(), 10.into(), 20.into(), 20.into()],
            "PrivateField" => Object::string_literal("preserve me"),
        });
        let child = document.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "IRT" => reply, "P" => page,
            "NM" => Object::string_literal("reply-two"), "Contents" => Object::string_literal("nested reply"),
            "T" => Object::string_literal("Second author"), "Rect" => vec![10.into(), 10.into(), 20.into(), 20.into()],
        });
        if let Some(name) = malformed_name {
            let id = if name == "reply-one" { reply } else { child };
            document.get_dictionary_mut(id).unwrap().set("State", Object::Name(b"Marked".to_vec()));
        }
        let mut annots = get_page_annots(&document, page).unwrap();
        annots.extend([Object::Reference(reply), Object::Reference(child)]);
        document.get_dictionary_mut(page).unwrap().set("Annots", annots);
        let mut bytes = Vec::new(); document.save_to(&mut bytes).unwrap();
        document = Document::load_mem(&bytes).unwrap();
        let parsed = collect_parsed_annotations(&document, "").unwrap();
        let saved_note = parsed.iter().find_map(|entry| match entry { PdfAnnotationParseEntry::Note(value) => Some(value.clone()), _ => None }).expect("parent note must remain canonical when reply metadata is unreadable");
        let readable_count = if malformed_name.is_some() { 1 } else { 2 };
        assert_eq!(saved_note.replies.len(), readable_count);
        if let Some(name) = malformed_name {
            assert!(parsed.iter().any(|entry| matches!(entry, PdfAnnotationParseEntry::Foreign(value)
                if value.name == name && value.reason == "/State must be a PDF string")));
        }
        document = recovery_save(document, &NativeMutationsFile { deletes: vec![AnnotationDelete {
            page_index: 0, object_number: Some(root.0), generation_number: Some(root.1), stable_key: None, created_at: None,
        }], ..Default::default() }, append);
        assert!(collect_parsed_annotations(&document, "").unwrap().is_empty());
        let mut note = binding_note(); note.recovery_data = saved_note.recovery_data;
        if earlier_release {
            let data = note.recovery_data.as_deref().unwrap();
            let bytes: Vec<u8> = (0..data.len()).step_by(2).map(|at| u8::from_str_radix(&data[at..at + 2], 16).unwrap()).collect();
            let mut graph = Document::load_mem(&bytes).unwrap();
            assert!(graph.trailer.remove(b"EVBPages").is_some());
            let mut bytes = Vec::new(); graph.save_to(&mut bytes).unwrap();
            note.recovery_data = Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect());
            decode_note_recovery(note.recovery_data.as_deref().unwrap()).unwrap();
        }
        let mutations = NativeMutationsFile { notes: vec![note], ..Default::default() };
        document = recovery_save(document, &mutations, append);
        let parsed = collect_parsed_annotations(&document, "").unwrap();
        let restored = parsed.iter().find_map(|entry| match entry { PdfAnnotationParseEntry::Note(value) => Some(value), _ => None }).unwrap();
        let PdfAnnotationParseLocation::Indirect { object_number: restored_obj, generation_number: restored_gen } = restored.location else {
            panic!("restored note must be indirect");
        };
        assert_ne!(restored_obj, root.0 as u64);
        assert_eq!(restored.replies.len(), readable_count);
        let recovered_replies = get_page_annots(&document, page).unwrap().into_iter()
            .filter_map(|object| object.as_reference().ok())
            .filter(|id| document.get_dictionary(*id).unwrap().has(b"IRT"))
            .collect::<Vec<_>>();
        assert_eq!(recovered_replies.len(), 2, "recovery must retain unreadable replies too");
        let find_reply = |name: &str| *recovered_replies.iter().find(|id|
            read_annotation_name(document.get_dictionary(**id).unwrap()).as_deref() == Some(name)).unwrap();
        let reply_ref = find_reply("reply-one");
        let child_ref = find_reply("reply-two");
        assert_eq!(annotation_related_ref(document.get_dictionary(child_ref).unwrap(), b"IRT"), Some(reply_ref));
        if let Some(name) = malformed_name {
            assert_eq!(document.get_dictionary(find_reply(name)).unwrap().get(b"State").unwrap(),
                &Object::Name(b"Marked".to_vec()));
        }
        assert_eq!(pdf_string_to_text(document.get_dictionary(reply_ref).unwrap().get(b"PrivateField").unwrap()).unwrap(), "preserve me");
        let data = mutations.notes[0].recovery_data.as_deref().unwrap();
        let root = (restored_obj as u32, restored_gen as u16);
        let annots = get_page_annots(&document, page).unwrap();
        validate_note_recovery(&document, data, root, &annots).unwrap();
        document.get_dictionary_mut(reply_ref).unwrap().set("Contents", Object::string_literal("corrupted reply"));
        assert!(validate_note_recovery(&document, data, root, &annots).is_err());
    }
}

#[test]
fn saved_deleted_note_returns_cross_page_replies_to_their_own_page_in_both_writers() {
    // A note on the second page answered on the first: Delete takes the
    // thread from both pages, and Undo puts each reply back on the first. A
    // reply leaves the page that lists it whatever its /P names: its page, no
    // page, or an object the file does not hold.
    for (append, named_page) in [false, true].into_iter().flat_map(|append| ["own", "none", "missing"].map(|named| (append, named))) {
        let (mut document, first) = create_test_document();
        let pages = document.get_dictionary(first).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
        let second = document.add_object(dictionary! {"Type" => "Page", "Parent" => pages});
        let tree = document.get_dictionary_mut(pages).unwrap();
        tree.set("Kids", vec![Object::Reference(first), Object::Reference(second)]);
        tree.set("Count", 2);
        let note = || FreeTextNote { page_index: 1, ..binding_note() };
        let mut document = recovery_save(document, &NativeMutationsFile { notes: vec![note()], ..Default::default() }, append);
        let root = get_page_annots(&document, second).unwrap().into_iter().filter_map(|object| object.as_reference().ok()).find(|id| annotation_subtype(document.get_dictionary(*id).unwrap()) == "text").unwrap();
        let mut reply = dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "IRT" => root, "NM" => Object::string_literal("reply-one"),
            "Contents" => Object::string_literal("cross-page reply"), "Rect" => vec![10.into(), 10.into(), 20.into(), 20.into()],
        };
        match named_page {
            "own" => reply.set("P", first),
            "missing" => reply.set("P", Object::Reference((999_999, 0))),
            _ => {}
        }
        let reply = document.add_object(reply);
        let child = document.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "IRT" => reply, "NM" => Object::string_literal("reply-two"),
            "Contents" => Object::string_literal("nested reply"), "Rect" => vec![10.into(), 10.into(), 20.into(), 20.into()],
        });
        document.get_dictionary_mut(first).unwrap().set("Annots", vec![Object::Reference(reply), Object::Reference(child)]);
        let mut bytes = Vec::new(); document.save_to(&mut bytes).unwrap();
        document = Document::load_mem(&bytes).unwrap();
        let parsed_note = |document: &Document| collect_parsed_annotations(document, "").unwrap().into_iter().find_map(|entry| match entry { PdfAnnotationParseEntry::Note(value) => Some(value), _ => None });
        let saved_note = parsed_note(&document).unwrap();
        assert_eq!(saved_note.replies.len(), 2);
        let delete = AnnotationDelete { page_index: 1, object_number: Some(root.0), generation_number: Some(root.1), stable_key: None, created_at: None };
        document = recovery_save(document, &NativeMutationsFile { deletes: vec![delete], ..Default::default() }, append);
        assert_eq!(get_page_annots(&document, first).unwrap(), Vec::<Object>::new(), "the replies leave their own page");
        assert!(parsed_note(&document).is_none());
        let mutations = NativeMutationsFile { notes: vec![FreeTextNote { recovery_data: saved_note.recovery_data, ..note() }], ..Default::default() };
        document = recovery_save(document, &mutations, append);
        let restored = parsed_note(&document).unwrap();
        assert_eq!(restored.replies.len(), 2);
        let on_page = |page| get_page_annots(&document, page).unwrap().into_iter().filter_map(|object| object.as_reference().ok()).filter(|id| document.get_dictionary(*id).unwrap().has(b"IRT")).collect::<Vec<_>>();
        assert!(on_page(second).is_empty(), "no reply moves to the note's page");
        let returned = on_page(first);
        assert_eq!(returned.len(), 2, "both replies return to the first page");
        assert!(returned.iter().all(|id| annotation_page_id(&document, *id) == Some(first)));
        let annots = [get_page_annots(&document, first).unwrap(), get_page_annots(&document, second).unwrap()].concat();
        let PdfAnnotationParseLocation::Indirect { object_number, generation_number } = restored.location else {
            panic!("restored note must be indirect");
        };
        let root = (object_number as u32, generation_number as u16);
        validate_note_recovery(&document, mutations.notes[0].recovery_data.as_deref().unwrap(), root, &annots).unwrap();
    }
}

#[test]
fn restored_note_revision_publishes_a_clean_trailer() {
    // Undo of a saved note deletion appends the restored thread. The recovery
    // graph carries its own cross-reference stream, which is not part of the
    // annotation and is never written into the revision, so its fresh object
    // number must not be allocated: /Size then runs one past the last object
    // the saved file defines and qpdf rejects the trailer it published.
    let (mut document, first) = create_test_document();
    // An imported file, as pdf-lib writes one: a classic cross-reference table.
    // A cross-reference stream would land on the object number a stray
    // allocation leaves behind and hide the gap from qpdf.
    document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    document.get_dictionary_mut(first).unwrap().set("Resources", Object::Dictionary(Dictionary::new()));
    let pages = document.get_dictionary(first).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
    let second = document.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Resources" => Object::Dictionary(Dictionary::new()),
    });
    let tree = document.get_dictionary_mut(pages).unwrap();
    tree.set("Kids", vec![Object::Reference(first), Object::Reference(second)]);
    tree.set("Count", 2);
    let note = || FreeTextNote { page_index: 1, ..binding_note() };
    let document = recovery_save(document, &NativeMutationsFile { notes: vec![note()], ..Default::default() }, true);
    let parsed_note = |document: &Document| collect_parsed_annotations(document, "").unwrap().into_iter().find_map(|entry| match entry { PdfAnnotationParseEntry::Note(value) => Some(value), _ => None });
    let saved_note = parsed_note(&document).unwrap();
        let PdfAnnotationParseLocation::Indirect { object_number, generation_number } = saved_note.location else {
            panic!("saved note must be indirect");
        };
        let delete = AnnotationDelete {
            page_index: 1,
            object_number: Some(object_number as u32),
            generation_number: Some(generation_number as u16),
            stable_key: None,
            created_at: None,
        };
    let mut document = recovery_save(document, &NativeMutationsFile { deletes: vec![delete], ..Default::default() }, true);
    assert!(parsed_note(&document).is_none(), "the saved deletion removes the note");

    let restore = NativeMutationsFile { notes: vec![FreeTextNote { recovery_data: saved_note.recovery_data, ..note() }], ..Default::default() };
    let pdf = temp_pdf_path("restored-note-trailer");
    let _cleanup = RemovePdfFilesOnDrop([pdf.clone()]);
    document.save(&pdf).unwrap();
    // The saved deletion is the base the Undo appends to, so it must be clean
    // too: a warning there would hide which revision published the defect.
    assert_qpdf_check_clean(&pdf, "the saved deletion");
    append_native_mutations(&pdf, &pdf, &restore, "D:20260908120000Z").unwrap();
    assert_qpdf_check_clean(&pdf, "the restored note revision");
    let document = Document::load(&pdf).unwrap();
    let restored = parsed_note(&document).expect("the revision restores the note");
    assert_eq!(restored.contents, saved_note.contents);
    assert_eq!(get_page_annots(&document, first).unwrap(), Vec::<Object>::new());
    assert_eq!(get_page_annots(&document, second).unwrap().len(), 2, "the restored note and its popup return to its page");
}

fn assert_qpdf_check_clean(pdf: &Path, revision: &str) {
    let qpdf = markup_external_tool::tool_path("QPDF_PATH", "qpdf", "qpdf");
    let check = std::process::Command::new(qpdf).arg("--check").arg(pdf).output().unwrap();
    assert!(
        check.status.success() && check.stderr.is_empty(),
        "qpdf --check rejected {revision}: {}",
        String::from_utf8_lossy(&check.stderr),
    );
}

#[test]
fn restored_text_box_without_appearance_publishes_a_clean_trailer() {
    // Undo of a saved deletion of an imported text box that has no /AP. Its
    // recovery graph strips /Popup, so the restore writes no popup and must not
    // reserve a number for one: as the last allocation it would leave /Size
    // one past the last object the revision defines.
    let (mut document, page) = create_test_document();
    document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    document.get_dictionary_mut(page).unwrap().set("Resources", Object::Dictionary(Dictionary::new()));
    let root = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "P" => page, "NM" => Object::string_literal("surface-text-box"),
        "Contents" => Object::string_literal("Imported text"), "Rect" => vec![10.into(), 20.into(), 150.into(), 70.into()],
        "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
    });
    document.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(root)]);
    let parsed = collect_parsed_annotations(&document, "").unwrap();
    let PdfAnnotationParseEntry::TextBox(original) = &parsed[0] else { panic!("{:?}", parsed[0]) };
    let recovery_data = original.recovery_data.clone().expect("an editable text box carries its recovery graph");
    let pdf = temp_pdf_path("restored-text-box-trailer");
    let _cleanup = RemovePdfFilesOnDrop([pdf.clone()]);
    document.save(&pdf).unwrap();
    assert_qpdf_check_clean(&pdf, "the imported text box");
    let delete = AnnotationDelete { page_index: 0, object_number: Some(root.0), generation_number: Some(root.1), stable_key: None, created_at: None };
    append_native_mutations(&pdf, &pdf, &NativeMutationsFile { deletes: vec![delete], ..Default::default() }, "D:20260908120000Z").unwrap();
    assert_qpdf_check_clean(&pdf, "the saved deletion");
    let restore = serde_json::json!({"pageIndex":0,"stableKey":"surface-text-box","text":"Imported text","rect":[10,20,150,70],"rotation":0,"fontSize":12,"color":[0,0,0],"originalAppearance":{"recoveryData":recovery_data}});
    let restore = NativeMutationsFile { text_boxes: vec![serde_json::from_value(restore).unwrap()], ..Default::default() };
    append_native_mutations(&pdf, &pdf, &restore, "D:20260908120000Z").unwrap();
    assert_qpdf_check_clean(&pdf, "the restored text box revision");
    let parsed = collect_parsed_annotations(&Document::load(&pdf).unwrap(), "").unwrap();
    let PdfAnnotationParseEntry::TextBox(restored) = &parsed[0] else { panic!("{:?}", parsed[0]) };
    assert_eq!(restored.text, "Imported text");
    assert_eq!(restored.rect, original.rect);
}

#[test]
fn native_shape_postconditions_reject_style_and_geometry_corruption() {
    let (mut document, page) = create_test_document();
    let mut shape = rectangle_shape("shape-semantic", "#123456");
    shape.shape_type = "arrow".into(); shape.x = 0.8; shape.y = 0.7; shape.x2 = Some(0.2); shape.y2 = Some(0.1);
    shape.fill_color = None; shape.line_start_style = Some("openArrow".into()); shape.line_end_style = Some("closedArrow".into());
    let view = resolve_page_view(&document, page).unwrap();
    let dict = create_shape_annotation_dict(&shape, view, 0, "").unwrap();
    validate_shape_semantics(&document, &dict, &shape, view, 0).unwrap();
    for (key, bad) in [
        ("Subtype", Object::Name(b"Square".to_vec())),
        ("L", Object::Array(vec![0.into(), 0.into(), 1.into(), 1.into()])),
        ("LE", Object::Array(vec![Object::Name(b"None".to_vec()), Object::Name(b"None".to_vec())])),
        ("CA", number_object(0.9)),
        ("C", Object::Array(vec![0.into(), 0.into(), 0.into()])),
        ("BS", Object::Dictionary(dictionary! {"W" => 50})),
    ] {
        let mut corrupted = dict.clone(); corrupted.set(key, bad);
        assert!(validate_shape_semantics(&document, &corrupted, &shape, view, 0).is_err(), "accepted corrupted {key}");
    }
    let mut unsupported = dict;
    unsupported.set("LE", vec![Object::Name(b"Circle".to_vec()), Object::Name(b"None".to_vec())]);
    let id = document.add_object(unsupported);
    document.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(id)]);
    assert!(matches!(collect_parsed_annotations(&document, "").unwrap()[0], PdfAnnotationParseEntry::Foreign(_)));
}

#[test]
fn rotated_stamp_keeps_unrotated_rect_across_intrinsic_page_rotations_and_writers() {
    let _cleanup = PlacedImageTestCleanup;
    for append in [false, true] {
        for page_rotation in [0, 90, 180, 270] {
            let (mut document, page) = create_test_document();
            document.get_dictionary_mut(page).unwrap().set("CropBox", vec![10.into(), 20.into(), 610.into(), 920.into()]);
            document.get_dictionary_mut(page).unwrap().set("MediaBox", vec![10.into(), 20.into(), 610.into(), 920.into()]);
            document.get_dictionary_mut(page).unwrap().set("Rotate", Object::Integer(page_rotation));
            let mut image = placed_jpeg_mutation();
            image.stable_key = Some("rotated-canonical-image".into());
            image.x = -0.05; image.y = 0.4; image.width = 0.3; image.height = 0.05;
            image.rotation_degrees = Some(90.0);
            validate_placed_images(std::slice::from_ref(&image)).unwrap();
            document = recovery_save(document, &NativeMutationsFile { placed_images: vec![image], ..Default::default() }, append);
            for _ in 0..2 {
                let entries = collect_parsed_annotations(&document, "").unwrap();
                let stamp = match &entries[0] { PdfAnnotationParseEntry::Stamp(stamp) => stamp, other => panic!("expected stamp, got {other:?}") };
                for (actual, expected) in [(stamp.rect.left, -0.05), (stamp.rect.top, 0.4), (stamp.rect.width, 0.3), (stamp.rect.height, 0.05)] {
                    assert!((actual - expected).abs() < 1e-6, "canonical image rect drifted: {actual} vs {expected}, page rotation {page_rotation}");
                }
                assert_eq!(stamp.rotation, 90.0);
                let mutation: PlacedImageGeometryUpdate = serde_json::from_value(serde_json::json!({
                    "pageIndex": 0, "stableKey": "rotated-canonical-image",
                    "annotationId": format!("{}R{}", stamp.object_number, stamp.generation_number),
                    "x": stamp.rect.left, "y": stamp.rect.top, "width": stamp.rect.width, "height": stamp.rect.height, "rotationDegrees": stamp.rotation,
                })).unwrap();
                document = recovery_save(document, &NativeMutationsFile { placed_image_geometry_updates: vec![mutation], ..Default::default() }, append);
            }
        }
    }
}

#[test]
fn rotated_stamp_rejects_a_painted_footprint_outside_the_page() {
    let _cleanup = PlacedImageTestCleanup;
    let (document, page) = create_test_document();
    let mut image = placed_jpeg_mutation();
    image.x = 0.2; image.y = 0.1; image.width = 0.6; image.height = 0.8; image.rotation_degrees = Some(90.0);
    assert!(placed_image_geometry(&image, resolve_page_view(&document, page).unwrap(), 0).is_err());
}

#[test]
fn solid_bs_width_is_authoritative_and_dashed_shapes_stay_foreign() {
    let (mut document, page) = create_test_document();
    let shape = rectangle_shape("border-style", "#123456");
    let mut dict = create_shape_annotation_dict(&shape, resolve_page_view(&document, page).unwrap(), 0, "").unwrap();
    dict.set("BS", dictionary! { "W" => 7, "S" => "S" });
    let id = document.add_object(dict);
    document.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(id)]);
    let entries = collect_parsed_annotations(&document, "").unwrap();
    assert!(matches!(&entries[0], PdfAnnotationParseEntry::Shape(shape) if shape.stroke_width == 7.0));
    document.get_dictionary_mut(id).unwrap().set("BS", dictionary! { "W" => 7, "S" => "D", "D" => vec![3.into(), 2.into()] });
    assert!(matches!(collect_parsed_annotations(&document, "").unwrap()[0], PdfAnnotationParseEntry::Foreign(_)));
}

#[test]
fn deleting_a_managed_stamp_preserves_a_siblings_shared_appearance() {
    let _cleanup = PlacedImageTestCleanup;
    for append in [false, true] {
        let (document, page) = create_test_document();
        let mut image = placed_jpeg_mutation();
        image.rotation_degrees = Some(0.0);
        let mut document = recovery_save(document, &NativeMutationsFile { placed_images: vec![image], ..Default::default() }, append);
        let original = get_page_annots(&document, page).unwrap()[0].as_reference().unwrap();
        let (appearance, _) = placed_image_appearance_refs(&document, original).unwrap();
        let before = document.get_object(appearance).unwrap().clone();
        let mut sibling = document.get_dictionary(original).unwrap().clone();
        sibling.set("NM", Object::string_literal("shared-appearance-sibling"));
        let sibling = document.add_object(sibling);
        document.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(original), Object::Reference(sibling)]);
        let document = recovery_save(document, &NativeMutationsFile { deletes: vec![AnnotationDelete {
            page_index: 0, object_number: Some(original.0), generation_number: Some(original.1), stable_key: None, created_at: None,
        }], ..Default::default() }, append);
        assert_eq!(document.get_object(appearance).unwrap(), &before);
        assert_eq!(get_page_annots(&document, page).unwrap(), vec![Object::Reference(sibling)]);
        assert!(matches!(collect_parsed_annotations(&document, "").unwrap()[0], PdfAnnotationParseEntry::Stamp(_)));
    }
}

#[test]
fn unavailable_note_recovery_streams_stay_foreign_instead_of_becoming_empty() {
    let (mut document, page) = create_test_document();
    let appearance = document.add_object(Object::Stream(Stream::with_position(dictionary! {"Length" => 128}, 0)));
    let note = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "NM" => Object::string_literal("unavailable-note"),
        "Rect" => vec![10.into(), 10.into(), 20.into(), 20.into()],
        "Contents" => Object::string_literal("preserve source"),
        "AP" => dictionary! {"N" => appearance},
    });
    document.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(note)]);
    assert!(matches!(&collect_parsed_annotations(&document, "").unwrap()[0], PdfAnnotationParseEntry::Foreign(entry) if entry.reason.contains("unavailable source stream")));
}

#[test]
fn arbitrary_managed_stamp_angles_survive_repeated_save_and_parse_exactly() {
    let _cleanup = PlacedImageTestCleanup;
    for append in [false, true] {
        for page_rotation in [0, 90, 180, 270] {
            for authored_rotation in [32.0, 45.0, 32.123_456_789] {
                let (mut document, page) = create_test_document();
                document.get_dictionary_mut(page).unwrap().set("MediaBox", vec![10.into(), 20.into(), 610.into(), 920.into()]);
                document.get_dictionary_mut(page).unwrap().set("Rotate", Object::Integer(page_rotation));
                let mut image = placed_jpeg_mutation();
                image.stable_key = Some("arbitrary-angle-image".into());
                image.x = 0.3; image.y = 0.3; image.width = 0.2; image.height = 0.1;
                image.rotation_degrees = Some(authored_rotation);
                document = recovery_save(document, &NativeMutationsFile { placed_images: vec![image], ..Default::default() }, append);
                for _ in 0..2 {
                    let entries = collect_parsed_annotations(&document, "").unwrap();
                    let stamp = match &entries[0] { PdfAnnotationParseEntry::Stamp(stamp) => stamp, other => panic!("expected arbitrary-angle stamp, got {other:?}") };
                    assert_eq!(stamp.rotation, authored_rotation);
                    for (actual, expected) in [(stamp.rect.left, 0.3), (stamp.rect.top, 0.3), (stamp.rect.width, 0.2), (stamp.rect.height, 0.1)] {
                        assert!((actual - expected).abs() < 1e-6);
                    }
                    let mutation: PlacedImageGeometryUpdate = serde_json::from_value(serde_json::json!({
                        "pageIndex": 0, "stableKey": "arbitrary-angle-image",
                        "annotationId": format!("{}R{}", stamp.object_number, stamp.generation_number),
                        "x": stamp.rect.left, "y": stamp.rect.top, "width": stamp.rect.width, "height": stamp.rect.height, "rotationDegrees": stamp.rotation,
                    })).unwrap();
                    document = recovery_save(document, &NativeMutationsFile { placed_image_geometry_updates: vec![mutation], ..Default::default() }, append);
                }
                let stamp_ref = get_page_annots(&document, page).unwrap()[0].as_reference().unwrap();
                document.get_dictionary_mut(stamp_ref).unwrap().remove(b"EVBImageRotation");
                let entries = collect_parsed_annotations(&document, "").unwrap();
                assert!(matches!(&entries[0], PdfAnnotationParseEntry::Stamp(stamp) if (stamp.rotation - authored_rotation).abs() < 0.0001));
                document.get_dictionary_mut(stamp_ref).unwrap().set("EVBImageRotation", Object::string_literal("7"));
                assert!(matches!(&collect_parsed_annotations(&document, "").unwrap()[0], PdfAnnotationParseEntry::Foreign(entry) if entry.reason.contains("rotation metadata differs")));
            }
        }
    }
}

#[test]
fn free_turned_small_placed_images_survive_all_page_rotations_angles_and_large_crop_origins() {
    let _cleanup = PlacedImageTestCleanup;
    let pages: [(&str, [i64; 4], [i64; 4]); 3] = [
        ("letter", [0, 0, 612, 792], [0, 0, 612, 792]),
        (
            "large-origin",
            [0, 0, 20_000, 20_000],
            [8_000, 9_000, 8_612, 9_792],
        ),
        (
            "narrow-large-origin",
            [0, 0, 20_000, 20_000],
            [10_500, 11_500, 10_700, 11_700],
        ),
    ];
    let angles: [f64; 12] = [
        -147.5, -32.5, -0.5, 0.0, 0.5, 32.5, 90.0, 125.5, 180.0, 215.0, 270.0, 327.5,
    ];
    for (case, media_box, crop_box) in pages {
        for page_rotation in [0, 90, 180, 270] {
            for authored_rotation in angles {
                let expected_angle = authored_rotation.rem_euclid(360.0);
                let (mut document, page) = create_test_document();
                let dict = document.get_dictionary_mut(page).unwrap();
                dict.set(
                    "MediaBox",
                    media_box.into_iter().map(Object::Integer).collect::<Vec<_>>(),
                );
                dict.set(
                    "CropBox",
                    crop_box.into_iter().map(Object::Integer).collect::<Vec<_>>(),
                );
                dict.set("Rotate", Object::Integer(page_rotation));

                // Small 30x15 pt footprint: exposes f32 /Rect quantization shear at large origins.
                let mut image = placed_jpeg_mutation();
                image.stable_key = Some("small-turned".into());
                let crop_w = (crop_box[2] - crop_box[0]) as f64;
                let crop_h = (crop_box[3] - crop_box[1]) as f64;
                let (disp_w, disp_h) = if matches!(page_rotation, 90 | 270) {
                    (crop_h, crop_w)
                } else {
                    (crop_w, crop_h)
                };
                let expected_w = 30.0 / disp_w;
                let expected_h = 15.0 / disp_h;
                let expected_x = 0.5 - expected_w / 2.0;
                let expected_y = 0.5 - expected_h / 2.0;
                image.width = expected_w;
                image.height = expected_h;
                image.x = expected_x;
                image.y = expected_y;
                image.rotation_degrees = Some(authored_rotation);

                document = recovery_save(
                    document,
                    &NativeMutationsFile {
                        placed_images: vec![image],
                        ..Default::default()
                    },
                    true,
                );
                let entries = collect_parsed_annotations(&document, "").unwrap();
                let stamp = match &entries[0] {
                    PdfAnnotationParseEntry::Stamp(stamp) => stamp,
                    other => panic!(
                        "{case} page_rot={page_rotation} angle={authored_rotation}: got {other:?}"
                    ),
                };
                assert_eq!(stamp.rotation, expected_angle);
                for (actual, expected) in [
                    (stamp.rect.left, expected_x),
                    (stamp.rect.top, expected_y),
                    (stamp.rect.width, expected_w),
                    (stamp.rect.height, expected_h),
                ] {
                    assert!(
                        (actual - expected).abs() < 4e-6,
                        "{case} page_rot={page_rotation} angle={authored_rotation}: {actual} vs {expected}"
                    );
                }

                // A follow-up geometry update (move + turn) must also pass validation and postconditions.
                let next_angle = (expected_angle + 11.25).rem_euclid(360.0);
                let update: PlacedImageGeometryUpdate = serde_json::from_value(serde_json::json!({
                    "pageIndex": 0,
                    "stableKey": "small-turned",
                    "annotationId": format!("{}R{}", stamp.object_number, stamp.generation_number),
                    "x": stamp.rect.left + 0.02,
                    "y": stamp.rect.top + 0.02,
                    "width": stamp.rect.width,
                    "height": stamp.rect.height,
                    "rotationDegrees": next_angle,
                }))
                .unwrap();
                document = recovery_save(
                    document,
                    &NativeMutationsFile {
                        placed_image_geometry_updates: vec![update],
                        ..Default::default()
                    },
                    true,
                );
                let entries = collect_parsed_annotations(&document, "").unwrap();
                let moved = match &entries[0] {
                    PdfAnnotationParseEntry::Stamp(stamp) => stamp,
                    other => panic!(
                        "after move {case} page_rot={page_rotation} angle={authored_rotation}: got {other:?}"
                    ),
                };
                assert_eq!(moved.rotation, next_angle);
            }
        }
    }

    // Mirrored/flipped appearance transforms (negative determinant) stay refused as Foreign.
    let (mut document, page) = create_test_document();
    let mut image = placed_jpeg_mutation();
    image.stable_key = Some("flipped".into());
    image.x = 0.3;
    image.y = 0.3;
    image.width = 0.2;
    image.height = 0.1;
    document = recovery_save(
        document,
        &NativeMutationsFile {
            placed_images: vec![image],
            ..Default::default()
        },
        false,
    );
    let stamp_ref = get_page_annots(&document, page).unwrap()[0]
        .as_reference()
        .unwrap();
    let ap_ref = document
        .get_dictionary(stamp_ref)
        .unwrap()
        .get(b"AP")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"N")
        .unwrap()
        .as_reference()
        .unwrap();
    let ap_stream = document
        .get_object_mut(ap_ref)
        .unwrap()
        .as_stream_mut()
        .unwrap();
    let bbox = ap_stream
        .dict
        .get(b"BBox")
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    let bbox_w = match &bbox[2] {
        Object::Real(v) => f64::from(*v),
        Object::Integer(v) => *v as f64,
        other => panic!("unexpected BBox width {other:?}"),
    };
    let text = String::from_utf8(ap_stream.decompressed_content().unwrap()).unwrap();
    let flipped = text.replacen("q\n", &format!("q\n-1 0 0 1 {bbox_w} 0 cm\n"), 1);
    ap_stream.set_plain_content(flipped.into_bytes());
    let parsed = collect_parsed_annotations(&document, "").unwrap();
    assert!(
        matches!(
            &parsed[0],
            PdfAnnotationParseEntry::Foreign(entry) if entry.reason.contains("flipped")
        ),
        "expected flipped refusal, got {:?}",
        parsed[0]
    );
}

#[test]
fn stretched_rotated_stamp_past_f32_half_step_is_refused() {
    // 45° stamp with /BBox [0 0 1.41 1.41] and /Rect [100000 10 100001.421875 11.41]:
    // X span is stretched by 0.011875 while the f32 ULP step at 100000 is 0.0078125
    // (half a step per edge = 0.0078125 total). The stretched stamp must be refused.
    let _cleanup = PlacedImageTestCleanup;
    let (mut document, page) = create_test_document();
    {
        let dict = document.get_dictionary_mut(page).unwrap();
        dict.set(
            "MediaBox",
            vec![
                Object::Integer(0),
                Object::Integer(0),
                Object::Integer(120_000),
                Object::Integer(1_000),
            ],
        );
        dict.set(
            "CropBox",
            vec![
                Object::Integer(99_900),
                Object::Integer(0),
                Object::Integer(100_100),
                Object::Integer(200),
            ],
        );
    }
    let mut image = placed_jpeg_mutation();
    image.stable_key = Some("stretched-45".into());
    image.x = 0.5;
    image.y = 0.5;
    image.width = 0.005;
    image.height = 0.005;
    image.rotation_degrees = Some(45.0);
    document = recovery_save(
        document,
        &NativeMutationsFile {
            placed_images: vec![image],
            ..Default::default()
        },
        false,
    );

    let stamp_ref = get_page_annots(&document, page).unwrap()[0]
        .as_reference()
        .unwrap();
    let ap_ref = document
        .get_dictionary(stamp_ref)
        .unwrap()
        .get(b"AP")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"N")
        .unwrap()
        .as_reference()
        .unwrap();
    // Set /BBox [0 0 1.41 1.41] and a 45° square image inside it, then stretch /Rect X span to 1.421875.
    {
        let ap_stream = document
            .get_object_mut(ap_ref)
            .unwrap()
            .as_stream_mut()
            .unwrap();
        ap_stream.dict.set(
            "BBox",
            vec![
                Object::Real(0.0),
                Object::Real(0.0),
                Object::Real(1.41),
                Object::Real(1.41),
            ],
        );
        let existing = String::from_utf8(ap_stream.decompressed_content().unwrap()).unwrap();
        let do_line = existing
            .lines()
            .find(|line| line.trim_end().ends_with(" Do"))
            .expect("expected Do operator in stamp AP")
            .trim()
            .to_owned();
        let s = 1.41_f64 / 2.0_f64.sqrt();
        let half = 0.705_f64;
        let cos45 = std::f64::consts::FRAC_1_SQRT_2;
        let a = s * cos45;
        let b = -s * cos45;
        let c = s * cos45;
        let d = s * cos45;
        let tx = half - 0.5 * (a + c);
        let ty = half - 0.5 * (b + d);
        let content = format!("q\n{a:.6} {b:.6} {c:.6} {d:.6} {tx:.6} {ty:.6} cm\n{do_line}\nQ\n");
        ap_stream.set_plain_content(content.into_bytes());
    }
    document.get_dictionary_mut(stamp_ref).unwrap().set(
        "Rect",
        vec![
            Object::Real(100_000.0),
            Object::Real(10.0),
            Object::Real(100_001.421_875_f64 as f32),
            Object::Real(11.41),
        ],
    );

    let parsed = collect_parsed_annotations(&document, "").unwrap();
    assert!(
        matches!(
            &parsed[0],
            PdfAnnotationParseEntry::Foreign(entry) if entry.reason.contains("not rectangular")
        ),
        "expected stretched rotated stamp to be refused as not rectangular, got {:?}",
        parsed[0]
    );
}

#[test]
fn markup_author_survives_creation_updates_and_omission_in_both_writers() {
    for append in [false, true] {
        let (document, _) = create_test_document();
        let hint: MarkupSubtypeHint = serde_json::from_value(serde_json::json!({
            "subtype": "Highlight", "pageIndex": 0,
            "markerRect": {"left": 0.2, "top": 0.2, "width": 0.3, "height": 0.1},
            "appAnnotationId": "author-roundtrip", "source": "editor", "author": "Автор Հայ",
            "color": "#ffd400", "opacity": 0.35
        })).unwrap();
        let mut mutations = NativeMutationsFile { markup: Some(MarkupMutation {hints: vec![hint]}), ..Default::default() };
        let mut document = recovery_save(document, &mutations, append);
        for author in [Some("Автор Հայ"), Some("Updated author"), None] {
            let parsed = collect_parsed_annotations(&document, "").unwrap();
            let highlight = parsed.iter().find_map(|entry| match entry {PdfAnnotationParseEntry::Highlight(value) => Some(value), _ => None}).unwrap();
            let object_id = (highlight.object_number as u32, highlight.generation_number as u16);
            let hint = &mut mutations.markup.as_mut().unwrap().hints[0];
            hint.annotation_id = Some(format_pdf_object_ref(object_id));
            hint.author = author.map(str::to_string);
            hint.opacity = Some(0.35);
            document = recovery_save(document, &mutations, append);
            let parsed = collect_parsed_annotations(&document, "").unwrap();
            let highlight = parsed.iter().find_map(|entry| match entry {PdfAnnotationParseEntry::Highlight(value) => Some(value), _ => None}).unwrap();
            assert_eq!(highlight.author.as_deref(), Some(author.unwrap_or("Updated author")));
            assert_eq!(highlight.color, "#ffd400");
            assert!((highlight.opacity - 0.35).abs() < 0.000001);
            if author.is_some() {
                let mut corrupted = document.clone();
                corrupted.get_dictionary_mut(object_id).unwrap().set("T", Object::string_literal("Wrong author"));
                assert!(validate_markup_document_postconditions(&corrupted, mutations.markup.as_ref().unwrap()).is_err());
            }
        }
    }
}

#[test]
fn shape_author_survives_both_writers_and_omitted_updates() {
    for append in [false, true] {
        let (document, _) = create_test_document();
        let mut shape = rectangle_shape("evb-shape:author", "#ff0000");
        shape.author = Some("Shape author Հայ".to_string());
        let mut mutations = NativeMutationsFile {shapes: Some(ShapesMutation { total_pages: 1, rewrite_shape_state: false, shapes: vec![shape], deleted_annotation_ids: vec![], deleted_stable_keys: vec![] }), ..Default::default()};
        let mut document = recovery_save(document, &mutations, append);
        for author in [Some("Updated shape author"), None] {
            mutations.shapes.as_mut().unwrap().shapes[0].author = author.map(str::to_string);
            document = recovery_save(document, &mutations, append);
            let parsed = collect_parsed_annotations(&document, "").unwrap();
            let shape = parsed.iter().find_map(|entry| match entry {PdfAnnotationParseEntry::Shape(value) => Some(value), _ => None}).unwrap();
            assert_eq!(shape.author.as_deref(), Some("Updated shape author"));
            if author.is_some() {
                let mut corrupted = document.clone();
                corrupted.get_dictionary_mut((shape.object_number as u32, shape.generation_number as u16)).unwrap().set("T", Object::string_literal("Wrong author"));
                assert!(validate_shapes_document_postconditions(&corrupted, mutations.shapes.as_ref().unwrap()).is_err());
            }
        }
    }
}

#[test]
fn subpoint_text_box_fit_writes_a_positive_reopenable_size() {
    let geometry = crate::text_box_font::geometry(
        PdfRect {
            x1: 0.0,
            y1: 0.0,
            x2: 0.5,
            y2: 10.0,
        },
        0,
        0,
    )
    .unwrap();
    let text = "Small box";
    let (size, _) = crate::annotations::fit_text_box(
        crate::annotations::TextSizePolicy::Fixed(12.0),
        &geometry,
        &crate::text_box_font::FONTS,
        |width, size| crate::text_box_font::layout(text, width, size),
        crate::annotations::TextAlignment::Direction,
    );
    assert!(size > 0.0 && size < 1.0, "fitted size: {size}");

}

#[test]
fn dangling_and_non_dictionary_annotations_leave_valid_entries_readable() {
    let (mut document, page_id) = create_test_document();
    let note = document.add_object(dictionary! {"Type" => "Annot", "Subtype" => "Text", "Rect" => vec![10.into(),20.into(),30.into(),40.into()], "Contents" => Object::string_literal("Kept note")});
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(note)]);
    let expected = collect_parsed_annotations(&document, "D:20261013000000Z").unwrap();
    let dangling = document.new_object_id();
    let scalar = document.add_object(Object::Integer(42));
    document.get_dictionary_mut(page_id).unwrap().set(
        "Annots",
        vec![
            Object::Reference(dangling),
            Object::Reference(note),
            Object::Reference(scalar),
        ],
    );
    let actual = collect_parsed_annotations(&document, "D:20261013000000Z").unwrap();
    assert_eq!(
        serde_json::to_value(actual).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
}

fn register_label_group(source: &mut Document) -> ObjectId {
    let group = source.add_object(dictionary! {
        "Type" => "OCG", "Name" => Object::string_literal("Labels")
    });
    source.catalog_mut().unwrap().set(
        "OCProperties",
        dictionary! {
            "OCGs" => vec![Object::Reference(group)], "D" => dictionary! {"BaseState" => "ON"}
        },
    );
    group
}

fn check_moved_label_layer(membership: bool, keep_paint: bool) {
    let (mut source, page) = create_test_document();
    source.version = "1.7".into();
    let group = register_label_group(&mut source);
    let layer = if membership {
        source.add_object(dictionary! {
            "Type" => "OCMD", "OCGs" => vec![Object::Reference(group)], "P" => "AllOn"
        })
    } else {
        group
    };
    let form = source.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 80.into(), 30.into()],
            "Resources" => dictionary! {"Font" => dictionary! {
                "F1" => dictionary! {"Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica"}
            }}
        },
        b"BT /F1 12 Tf 2 10 Td (Label) Tj ET".to_vec(),
    ));
    let root = source.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "P" => page, "OC" => layer,
        "NM" => Object::string_literal("label"), "Contents" => Object::string_literal("Label"),
        "Rect" => vec![10.into(), 20.into(), 90.into(), 50.into()],
        "DA" => Object::string_literal("/F1 12 Tf 0 g"), "AP" => dictionary! {"N" => form}
    });
    let sibling = source.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Line", "P" => page, "OC" => layer,
        "Rect" => vec![10.into(), 60.into(), 90.into(), 70.into()],
        "L" => vec![10.into(), 60.into(), 90.into(), 70.into()]
    });
    set_annots(&mut source, page, &[root, sibling]);
    let parsed = collect_parsed_annotations(&source, "").unwrap();
    let PdfAnnotationParseEntry::TextBox(label) = &parsed[0] else {
        panic!("{parsed:?}")
    };
    let mut plan = serde_json::json!({
        "pageIndex":0, "stableKey":"label", "annotationId":format_pdf_object_ref(root),
        "text":"Label", "rect":[60,30,140,60], "rotation":0, "fontSize":12, "color":[0,0,0]
    });
    if keep_paint {
        plan["originalAppearance"] =
            serde_json::json!({"recoveryData":label.recovery_data.as_ref().unwrap()});
    }
    let mutations = NativeMutationsFile {
        text_boxes: vec![serde_json::from_value(plan).unwrap()],
        ..Default::default()
    };
    for append in [false, true] {
        let saved = recovery_save(source.clone(), &mutations, append);
        let moved = saved.get_dictionary(root).unwrap();
        let rect = parse_rect(moved.get(b"Rect").unwrap()).unwrap();
        assert_eq!([rect.x1, rect.y1, rect.x2, rect.y2], [60., 30., 140., 60.]);
        assert_eq!(moved.get(b"P").unwrap().as_reference().unwrap(), page);
        let props = saved.catalog().unwrap().get(b"OCProperties").unwrap().as_dict().unwrap();
        let registered = props.get(b"OCGs").unwrap().as_array().unwrap()[0].as_reference().unwrap();
        let oc = moved.get(b"OC").unwrap().as_reference().unwrap();
        let sibling = saved.get_dictionary(sibling).unwrap();
        let other = sibling.get(b"OC").unwrap().as_reference().unwrap();
        assert_eq!(other, layer);
        assert_eq!(
            oc, other,
            "both annotations must obey the same layer switch"
        );
        let bound = if membership {
            let membership = saved.get_dictionary(oc).unwrap();
            membership.get(b"OCGs").unwrap().as_array().unwrap()[0].as_reference().unwrap()
        } else {
            oc
        };
        assert_eq!(bound, registered);
    }
}

#[test]
fn moved_label_in_place_keeps_the_layer_without_a_paint_snapshot() {
    // The 0.2.0 editor discarded recoveryData on every move.
    for membership in [false, true] {
        check_moved_label_layer(membership, false);
    }
}

#[test]
fn moved_label_keeps_the_registered_group() {
    check_moved_label_layer(false, true);
}

#[test]
fn moved_label_keeps_the_shared_membership_dictionary() {
    check_moved_label_layer(true, true);
}

#[test]
fn moving_a_foreign_label_translates_its_paint_in_preview_and_both_writers() {
    let ink = b"BT /Bold 12 Tf 2 10 Td (Label) Tj ET";
    for turn in [0, 90, 180, 270] {
        let (mut source, page) = create_test_document();
        source.get_dictionary_mut(page).unwrap().set("Rotate", turn);
        let font = source.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica-Bold"
        });
        let form = source.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 80.into(), 30.into()],
                "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 5.into(), 2.into()],
                "Resources" => dictionary!{"Font" => dictionary!{"Bold" => font}}
            },
            ink.to_vec(),
        ));
        let root = source.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "P" => page,
            "NM" => Object::string_literal("label"), "Contents" => Object::string_literal("Label"),
            "Rect" => vec![10.into(), 20.into(), 90.into(), 50.into()],
            "DA" => Object::string_literal("/Bold 12 Tf 0 g"), "AP" => dictionary!{"N" => form}
        });
        set_annots(&mut source, page, &[root]);
        let parsed = collect_parsed_annotations(&source, "").unwrap();
        let PdfAnnotationParseEntry::TextBox(label) = &parsed[0] else {
            panic!("{parsed:?}")
        };
        assert_eq!(label.rotation, turn);
        // Move the visible box to [60, 30, 140, 60]. Its layout turns about its centre.
        let rect = if turn % 180 == 0 {
            [60, 30, 140, 60]
        } else {
            [85, 5, 115, 85]
        };
        let plan = serde_json::json!({
            "pageIndex":0, "stableKey":"label", "annotationId":format_pdf_object_ref(root),
            "text":"Label", "rect":rect, "rotation":turn, "fontSize":12, "color":[0,0,0],
            "originalAppearance":{"recoveryData":label.recovery_data}
        });
        let preview = serde_json::json!({
            "page":{"view":[0,0,200,100],"rotation":turn,"userUnit":1},
            "textBoxes":[{"textBox":plan}]
        });
        let preview =
            build_text_box_appearance_pdf(serde_json::from_value(preview).unwrap()).unwrap();
        let entry = &preview.metadata.text_boxes[0];
        assert_eq!(entry.rect, [60., 30., 140., 60.]);
        let check = |doc: &Document, id| {
            let dict = doc.get_dictionary(id).unwrap();
            let rect = parse_rect(dict.get(b"Rect").unwrap()).unwrap();
            assert_eq!([rect.x1, rect.y1, rect.x2, rect.y2], entry.rect);
            assert_eq!(
                dict.get(b"DA").unwrap().as_str().unwrap(),
                b"/Bold 12 Tf 0 g"
            );
            let ap = doc
                .resolved(dict.get(b"AP").unwrap())
                .unwrap()
                .as_dict()
                .unwrap();
            let stream = doc
                .resolved(ap.get(b"N").unwrap())
                .unwrap()
                .as_stream()
                .unwrap();
            assert_eq!(stream.content.as_slice(), ink);
            let original = source.get_object(form).unwrap().as_stream().unwrap();
            for key in [b"Matrix".as_slice(), b"BBox"] {
                assert_eq!(
                    stream.dict.get(key).unwrap(),
                    original.dict.get(key).unwrap()
                );
            }
        };
        check(
            &Document::load_mem(&preview.data).unwrap(),
            parse_pdf_object_ref(&entry.annotation_id).unwrap(),
        );
        for append in [true, false] {
            let mut mutations = NativeMutationsFile {
                text_boxes: vec![serde_json::from_value(plan.clone()).unwrap()],
                ..Default::default()
            };
            let moved = recovery_save(source.clone(), &mutations, append);
            check(&moved, root);
            if turn == 90 {
                // The editor can turn the moved label in the same Save, or
                // after saving just its translation. Left deliberately means
                // zero here, the same number an old client might default to.
                for angle in [0, 180] {
                    let mut turned = plan.clone();
                    turned.as_object_mut().unwrap().remove("originalAppearance");
                    turned["rotation"] = serde_json::json!(angle);
                    turned["pageRotation"] = serde_json::json!(turn);
                    let request = |value| NativeMutationsFile {
                        text_boxes: vec![serde_json::from_value(value).unwrap()],
                        ..Default::default()
                    };
                    for base in [&source, &moved] {
                        let saved = recovery_save(base.clone(), &request(turned.clone()), append);
                        let parsed = collect_parsed_annotations(&saved, "").unwrap();
                        let PdfAnnotationParseEntry::TextBox(label) = &parsed[0] else {
                            panic!("{parsed:?}")
                        };
                        assert_eq!(label.rotation, angle);
                        let dict = saved.get_dictionary(root).unwrap();
                        let visible = parse_rect(dict.get(b"Rect").unwrap()).unwrap();
                        assert_eq!(
                            [visible.x1, visible.y1, visible.x2, visible.y2],
                            [85., 5., 115., 85.]
                        );
                        // Undo the turn across Save. The original form must
                        // return at its moved position, without EVB geometry.
                        let restored = recovery_save(saved, &mutations, append);
                        check(&restored, root);
                        let parsed = collect_parsed_annotations(&restored, "").unwrap();
                        assert!(
                            matches!(&parsed[0], PdfAnnotationParseEntry::TextBox(label) if label.rotation == turn)
                        );
                        assert!(!restored
                            .get_dictionary(root)
                            .unwrap()
                            .has(b"EVBTextGeometry"));
                    }
                    let mut old = turned.clone();
                    old.as_object_mut().unwrap().remove("pageRotation");
                    let mut wrong = turned.clone();
                    wrong["pageRotation"] = serde_json::json!(270);
                    let mut reuse = turned;
                    reuse["originalAppearance"] = plan["originalAppearance"].clone();
                    for stale in [old, wrong, reuse] {
                        let invalid = request(stale);
                        let mut copy = moved.clone();
                        let date = "D:20260908120000Z";
                        let error = if append {
                            append_native_mutations_to_bytes(
                                &saved_bytes(&mut copy),
                                &invalid,
                                date,
                            )
                            .map(drop)
                            .expect_err("ambiguous turn must refuse append")
                        } else {
                            apply_native_mutations(&mut copy, &invalid, date).unwrap_err()
                        };
                        assert!(
                            error
                                .to_string()
                                .contains("page-relative rotation was lost"),
                            "{error}"
                        );
                    }
                }
            }
            let edit = &mut mutations.text_boxes[0];
            edit.original_appearance = None;
            edit.text = "New".into();
            let changed = recovery_save(moved, &mutations, append);
            let dict = changed.get_dictionary(root).unwrap();
            assert_eq!(
                pdf_string_to_text(dict.get(b"Contents").unwrap()).as_deref(),
                Some("New")
            );
            let ap = changed
                .resolved(dict.get(b"AP").unwrap())
                .unwrap()
                .as_dict()
                .unwrap();
            assert_ne!(
                changed
                    .resolved(ap.get(b"N").unwrap())
                    .unwrap()
                    .as_stream()
                    .unwrap()
                    .content
                    .as_slice(),
                ink
            );
        }
    }
}

#[test]
fn original_text_box_appearance_survives_edit_save_undo_save_with_state_oc_and_metadata() {
    for append in [false, true] {
        for retained_source in [false, true] {
            let (mut source, page) = create_test_document();
            let font = source.add_object(dictionary! {"Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Times-Italic"});
            let form = source.add_object(Stream::new(dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(),0.into(),140.into(),50.into()], "Resources" => dictionary! {"Font" => dictionary! {"Foreign" => font}}}, b"BT /Foreign 18 Tf 0.0666667 0.0941176 0.152941 rg 0 20 Td (Original text) Tj ET".to_vec()));
            let group = source.add_object(dictionary! {"Type" => "OCG", "Name" => Object::string_literal("Original layer")});
            let optional = source.add_object(dictionary! {"Type" => "OCMD", "OCGs" => vec![Object::Reference(group)], "P" => "AnyOff"});
            let root = source.add_object(dictionary! {"Type" => "Annot", "Subtype" => "FreeText", "P" => page, "NM" => Object::string_literal("history-text"), "Contents" => Object::string_literal("Original text"), "Rect" => vec![10.into(),20.into(),150.into(),70.into()], "DA" => Object::string_literal("/Foreign 18 Tf 0.0666667 0.0941176 0.152941 rg"), "AP" => dictionary! {"N" => dictionary! {"Chosen" => form}}, "AS" => "Chosen", "OC" => optional, "F" => 12});
            if append {
                let contents = source.add_object(Object::string_literal("Original text"));
                source.get_dictionary_mut(root).unwrap().set("Contents", contents);
            }
            if retained_source {
                // Above the inline recovery cap, still an editable source. The
                // retained source carries all AP resources into the Save.
                let large = source.add_object(Stream::new(dictionary! {}, vec![42; 1024 * 1024 + 1]));
                source.get_object_mut(form).unwrap().as_stream_mut().unwrap().dict.set("Resources", dictionary! {"Font" => dictionary! {"Foreign" => font}, "PrivateResource" => large});
            }
            source.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(root)]);
            let original = collect_parsed_annotations(&source, "").unwrap();
            let PdfAnnotationParseEntry::TextBox(original) = &original[0] else { panic!("{:?}", original[0]) };
            assert_eq!(original.recovery_data.is_none(), retained_source);
            let mut original_plan = serde_json::json!({"pageIndex":0,"stableKey":"history-text","annotationId":format!("{}R{}",root.0,root.1),"text":"Original text","rect":[10,20,150,70],"rotation":0,"fontSize":18,"color":[17,24,39]});
            let mut edit = original_plan.clone(); edit["text"] = serde_json::json!("Edited portable text");
            let mut saved = recovery_save(source.clone(), &NativeMutationsFile {text_boxes:vec![serde_json::from_value(edit).unwrap()], ..Default::default()}, append);
            let popup = saved.add_object(dictionary! {"Type" => "Annot", "Subtype" => "Popup", "Parent" => root, "P" => page});
            let dict = saved.get_dictionary_mut(root).unwrap();
            dict.set("StructParent", 17);
            dict.set("Popup", popup); dict.set("T", Object::string_literal("Current author")); dict.set("Subj", Object::string_literal("Current subject"));
            original_plan["originalAppearance"] = if retained_source { serde_json::json!({"sourceAnnotationId":format!("{}R{}",root.0,root.1)}) } else { serde_json::json!({"recoveryData":original.recovery_data}) };
            let mut mutations = NativeMutationsFile {text_boxes:vec![serde_json::from_value(original_plan).unwrap()], ..Default::default()};
            if retained_source { hydrate_label_test_source(&mut mutations.text_boxes, &source); }
            let saved = recovery_save(saved, &mutations, append);
            let restored = saved.get_dictionary(root).unwrap();
            assert_eq!(restored.get(b"Contents").unwrap(), source.resolved(source.get_dictionary(root).unwrap().get(b"Contents").unwrap()).unwrap());
            assert_eq!(restored.get(b"Popup").unwrap().as_reference().unwrap(), popup);
            assert_eq!(restored.get(b"StructParent").unwrap().as_i64().unwrap(), 17);
            assert_eq!(pdf_string_to_text(restored.get(b"T").unwrap()).unwrap(), "Current author");
            assert_eq!(pdf_string_to_text(restored.get(b"Subj").unwrap()).unwrap(), "Current subject");
            assert_eq!(restored.get(b"F").unwrap().as_i64().unwrap(), 12);
            assert_eq!(saved.resolved(restored.get(b"OC").unwrap()).unwrap().as_dict().unwrap().get(b"P").unwrap().as_name().unwrap(), b"AnyOff");
            assert!(!restored.has(b"Rotate"));
            validate_text_box_recovery(&saved, &source, root, root).unwrap();
            let appearance = saved.resolved(restored.get(b"AP").unwrap()).unwrap().as_dict().unwrap();
            let states = saved.resolved(appearance.get(b"N").unwrap()).unwrap().as_dict().unwrap();
            let stream = saved.resolved(states.get(b"Chosen").unwrap()).unwrap().as_stream().unwrap();
            assert_eq!(stream.content, source.get_object(form).unwrap().as_stream().unwrap().content);
            mutations.text_boxes[0].text = "Different canonical text".to_string();
            let changed = recovery_save(saved, &mutations, append);
            assert_eq!(changed.get_dictionary(root).unwrap().get(b"Contents").unwrap(), &text_object("Different canonical text"));
        }
    }
}

fn text_box_recovery_budget_fixture() -> Document {
    let (mut document, first_page) = create_test_document();
    let pages = document.get_dictionary(first_page).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
    let second_page = document.add_object(dictionary! {"Type" => "Page", "Parent" => pages});
    let tree = document.get_dictionary_mut(pages).unwrap();
    tree.set("Kids", vec![Object::Reference(first_page), Object::Reference(second_page)]);
    tree.set("Count", 2);
    let program = crate::text_box_font::FONTS[2];
    let file = document.add_object(Stream::new(dictionary! {"Length1" => program.len() as i64}, program.to_vec()));
    let descriptor = document.add_object(dictionary! {"Type" => "FontDescriptor", "FontName" => "DejaVuSans", "Flags" => 32, "FontBBox" => vec![(-1021).into(),(-463).into(),1793.into(),1232.into()], "ItalicAngle" => 0, "Ascent" => 928, "Descent" => -236, "CapHeight" => 728, "StemV" => 80, "FontFile2" => file});
    let font = document.add_object(dictionary! {"Type" => "Font", "Subtype" => "TrueType", "BaseFont" => "DejaVuSans", "Encoding" => "WinAnsiEncoding", "FirstChar" => 32, "LastChar" => 126, "Widths" => Object::Array((32..=126).map(|_| Object::Integer(600)).collect()), "FontDescriptor" => descriptor});
    let form = document.add_object(Stream::new(dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(),0.into(),140.into(),50.into()], "Resources" => dictionary! {"Font" => dictionary! {"Foreign" => font}}}, b"BT /Foreign 18 Tf 0 g 0 20 Td (Original text) Tj ET".to_vec()));
    for (page_index, page) in [first_page, second_page].into_iter().enumerate() {
        let mut annots = Vec::new();
        for local in 0..5 {
            let index = page_index * 5 + local;
            let root = document.add_object(dictionary! {"Type" => "Annot", "Subtype" => "FreeText", "P" => page, "NM" => Object::string_literal(format!("budget-{index}")), "Contents" => Object::string_literal("Original text"), "Rect" => vec![10.into(),20.into(),150.into(),70.into()], "DA" => Object::string_literal("/Foreign 18 Tf 0 g"), "AP" => dictionary! {"N" => form}});
            if index == 0 { document.get_dictionary_mut(root).unwrap().set("BS", dictionary! {"W" => 1, "S" => "D"}); }
            annots.push(Object::Reference(root));
        }
        document.get_dictionary_mut(page).unwrap().set("Annots", annots);
    }
    document
}

#[test]
fn text_box_inline_recovery_is_bounded_across_pages_and_excludes_read_only_boxes() {
    let document = text_box_recovery_budget_fixture();
    let entries = collect_parsed_annotations(&document, "").unwrap();
    let boxes = entries.iter().map(|entry| match entry { PdfAnnotationParseEntry::TextBox(value) => value, _ => panic!("{entry:?}") }).collect::<Vec<_>>();
    assert_eq!(boxes.len(), 10);
    assert!(boxes[0].read_only);
    assert!(boxes[0].recovery_data.is_none());
    assert!(boxes[1].recovery_data.is_some(), "Read-only labels must not consume editable recovery admission");
    assert_eq!(boxes.iter().filter(|value| value.recovery_data.is_some()).count(), 1);
    assert!(boxes[5].recovery_data.is_none(), "The budget must not restart on another page");
    assert!(boxes[1..].iter().all(|value| !value.read_only && value.source.is_some()));
    let recovery_bytes: usize = boxes.iter().filter_map(|value| value.recovery_data.as_ref()).map(String::len).sum();
    assert!(recovery_bytes <= 2 * MAX_RECOVERY_BYTES);
    let output = serialize_annotation_parse(&document, "", 2 * MAX_RECOVERY_BYTES + 64 * 1024).unwrap();
    assert!(output.len() <= 2 * MAX_RECOVERY_BYTES + 64 * 1024);
}

#[test]
fn budget_omitted_text_box_recovery_still_restores_the_original_font_in_both_writers() {
    let source = text_box_recovery_budget_fixture();
    let entries = collect_parsed_annotations(&source, "").unwrap();
    for append in [false, true] {
        for index in [1, 9] {
            let PdfAnnotationParseEntry::TextBox(original) = &entries[index] else { panic!("{:?}", entries[index]) };
            assert_eq!(original.recovery_data.is_none(), index == 9);
            let root = (original.object_number as u32, original.generation_number as u16);
            let mut plan = serde_json::json!({"pageIndex":original.page_index,"stableKey":original.name,"annotationId":format_pdf_object_ref(root),"text":"Edited portable text","rect":[10,20,150,70],"rotation":0,"fontSize":18,"color":[0,0,0]});
            let saved = recovery_save(source.clone(), &NativeMutationsFile {text_boxes:vec![serde_json::from_value(plan.clone()).unwrap()], ..Default::default()}, append);
            plan["text"] = serde_json::json!(original.text);
            plan["originalAppearance"] = original.recovery_data.as_ref().map_or_else(|| serde_json::json!({"sourceAnnotationId":format_pdf_object_ref(root)}), |data| serde_json::json!({"recoveryData":data}));
            let mut mutations = NativeMutationsFile {text_boxes:vec![serde_json::from_value(plan).unwrap()], ..Default::default()};
            hydrate_label_test_source(&mut mutations.text_boxes, &source);
            let restored = recovery_save(saved, &mutations, append);
            validate_text_box_recovery(&restored, &source, root, root).unwrap();
            let annotation = restored.get_dictionary(root).unwrap();
            let appearance = restored.resolved(annotation.get(b"AP").unwrap()).unwrap().as_dict().unwrap();
            let form = restored.resolved(appearance.get(b"N").unwrap()).unwrap().as_stream().unwrap();
            assert_eq!(form.content, b"BT /Foreign 18 Tf 0 g 0 20 Td (Original text) Tj ET");
            let resources = restored.resolved(form.dict.get(b"Resources").unwrap()).unwrap().as_dict().unwrap();
            let fonts = restored.resolved(resources.get(b"Font").unwrap()).unwrap().as_dict().unwrap();
            let font = restored.resolved(fonts.get(b"Foreign").unwrap()).unwrap().as_dict().unwrap();
            let descriptor = restored.resolved(font.get(b"FontDescriptor").unwrap()).unwrap().as_dict().unwrap();
            let program = restored.resolved(descriptor.get(b"FontFile2").unwrap()).unwrap().as_stream().unwrap();
            assert_eq!(program.content, crate::text_box_font::FONTS[2]);
        }
    }
}

/// The restored text box draws its original appearance: wrapper, resources
/// and streams equal the source graph apart from identity and metadata.
fn validate_text_box_recovery(
    source: &impl PdfObjectSource,
    expected: &Document,
    expected_root: ObjectId,
    root: ObjectId,
) -> Result<()> {
    let without_metadata = |dict: &Dictionary| {
        let mut dict = dict.clone();
        dict.remove(b"Contents");
        for key in TEXT_BOX_METADATA_FIELDS {
            dict.remove(key);
        }
        Object::Dictionary(dict)
    };
    let a = recovery_semantic_object(
        expected,
        &without_metadata(expected.get_dictionary(expected_root)?),
        &mut HashSet::new(),
        0,
    )?;
    let b = recovery_semantic_object(
        source,
        &without_metadata(source.dictionary(root)?),
        &mut HashSet::new(),
        0,
    )?;
    if a != b {
        return Err(
            "Restored text box appearance differs from its original wrapper/resources".into(),
        );
    }
    Ok(())
}

/// The restored thread equals its source graph apart from fresh identities.
fn validate_note_recovery(
    document: &impl PdfObjectSource,
    data: &str,
    root: ObjectId,
    annots: &[Object],
) -> Result<()> {
    let graph = decode_note_recovery(data)?;
    let expected_root = graph.trailer.get(b"Root")?.as_reference()?;
    let expected_annots = graph.trailer.get(b"EVBAnnots")?.as_array()?;
    let expected =
        recovery_reply_signatures(&graph, expected_root, expected_annots, &mut HashSet::new())?;
    let actual = recovery_reply_signatures(document, root, annots, &mut HashSet::new())?;
    if expected != actual {
        return Err("Restored note reply graph differs from its source".into());
    }
    Ok(())
}

fn recovery_reply_signatures(
    source: &impl PdfObjectSource,
    parent: ObjectId,
    annots: &[Object],
    seen: &mut HashSet<ObjectId>,
) -> Result<Vec<String>> {
    if !seen.insert(parent) || seen.len() > MAX_RECOVERY_OBJECTS {
        return Err("Note reply graph contains a cycle or exceeds its ceiling".into());
    }
    let mut signatures = Vec::new();
    for reference in annots
        .iter()
        .filter_map(|object| object.as_reference().ok())
    {
        let dict = source.dictionary(reference)?;
        if annotation_related_ref(dict, b"IRT") != Some(parent) {
            continue;
        }
        if let Some(popup) = annotation_related_ref(dict, b"Popup") {
            if annotation_related_ref(source.dictionary(popup)?, b"Parent") != Some(reference) {
                return Err("Restored reply popup parent differs from its source".into());
            }
        }
        let normalized = recovery_semantic_object(
            source,
            &Object::Dictionary(dict.clone()),
            &mut HashSet::new(),
            0,
        )?;
        let children = recovery_reply_signatures(source, reference, annots, seen)?;
        signatures.push(format!("{normalized:?}:{children:?}"));
    }
    signatures.sort();
    Ok(signatures)
}

fn recovery_semantic_object(
    source: &impl PdfObjectSource,
    object: &Object,
    seen: &mut HashSet<ObjectId>,
    depth: usize,
) -> Result<Object> {
    if depth > 64 {
        return Err("Note graph semantic validation exceeds nesting ceiling".into());
    }
    Ok(match object {
        Object::Reference(id) => {
            if !seen.insert(*id) {
                return Ok(Object::Name(b"EVBCycle".to_vec()));
            }
            let result = recovery_semantic_object(source, source.object(*id)?, seen, depth + 1)?;
            seen.remove(id);
            result
        }
        Object::Dictionary(dict) => {
            let mut result = Dictionary::new();
            for (key, value) in dict.iter() {
                let annotation = dict.get(b"Type").ok().and_then(|v| v.as_name().ok())
                    == Some(b"Annot")
                    || matches!(
                        annotation_subtype(dict).as_str(),
                        "text" | "freetext" | "popup"
                    );
                if key.as_slice() == b"Length"
                    || (annotation && matches!(key.as_slice(), b"P" | b"IRT" | b"Parent"))
                {
                    continue;
                }
                result.set(
                    key.clone(),
                    recovery_semantic_object(source, value, seen, depth + 1)?,
                );
            }
            Object::Dictionary(result)
        }
        Object::Array(values) => Object::Array(
            values
                .iter()
                .map(|value| recovery_semantic_object(source, value, seen, depth + 1))
                .collect::<Result<Vec<_>>>()?,
        ),
        Object::Stream(stream) => {
            let dict = recovery_semantic_object(
                source,
                &Object::Dictionary(stream.dict.clone()),
                seen,
                depth + 1,
            )?
            .as_dict()?
            .clone();
            Object::Stream(Stream::new(dict, stream.content.clone()))
        }
        value => value.clone(),
    })
}

#[test]
fn saved_deleted_edited_text_box_retains_frame_in_both_writers() {
    for append in [false, true] {
        let (mut document, page) = create_test_document();
        let root = document.add_object(dictionary! {"Type" => "Annot", "Subtype" => "FreeText", "P" => page, "NM" => Object::string_literal("framed-history"), "Contents" => Object::string_literal("Original"), "Rect" => vec![10.into(),20.into(),150.into(),70.into()], "DA" => Object::string_literal("/Helv 18 Tf 1 0 0 RG 0 g"), "Border" => vec![0.into(),0.into(),2.into()], "C" => vec![1.into(),1.into(),0.into()], "RD" => vec![3.into(),4.into(),5.into(),6.into()]});
        document.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(root)]);
        let parsed = collect_parsed_annotations(&document, "").unwrap();
        let PdfAnnotationParseEntry::TextBox(original) = &parsed[0] else { panic!("expected text box") };
        let source = original.source.clone().unwrap();
        let mut edit = serde_json::json!({"pageIndex":0,"stableKey":"framed-history","annotationId":format!("{}R{}",root.0,root.1),"text":"Edited","rect":[10,20,150,70],"rotation":0,"fontSize":18,"color":[0,0,0]});
        document = recovery_save(document, &NativeMutationsFile {text_boxes:vec![serde_json::from_value(edit.clone()).unwrap()], ..Default::default()}, append);
        document = recovery_save(document, &NativeMutationsFile {deletes:vec![AnnotationDelete {page_index:0, object_number:Some(root.0), generation_number:Some(root.1), stable_key:Some("framed-history".into()), created_at:None}], ..Default::default()}, append);
        edit.as_object_mut().unwrap().remove("annotationId");
        edit["source"] = serde_json::to_value(&source).unwrap();
        document = recovery_save(document, &NativeMutationsFile {text_boxes:vec![serde_json::from_value(edit).unwrap()], ..Default::default()}, append);
        let parsed = collect_parsed_annotations(&document, "").unwrap();
        let PdfAnnotationParseEntry::TextBox(restored) = &parsed[0] else { panic!("expected restored text box") };
        assert_eq!(restored.text, "Edited");
        let restored_source = restored.source.as_ref().unwrap();
        assert_eq!(restored_source.border_width, source.border_width);
        assert_eq!(restored_source.border_color, source.border_color);
        assert_eq!(restored_source.background, source.background);
        assert_eq!(restored_source.raw_rd, source.raw_rd);
    }
}

fn hydrate_label_test_source(boxes: &mut [TextBoxMutation], source: &Document) {
    let bytes = saved_bytes(&mut source.clone());
    hydrate_text_box_original_appearances_from_source(
        boxes,
        SourcePdf::open(bytes.as_slice(), bytes.len() as u64).unwrap(),
    )
    .unwrap();
}

fn label_with_page_action(key: &str) -> (Document, ObjectId, ObjectId) {
    let (mut source, page, destination) = two_page_document();
    let action = source.add_object(dictionary! {
        "S" => "GoTo", "D" => vec![Object::Reference(destination), Object::Name(b"Fit".to_vec())]
    });
    let value = match key {
        "AA" => source.add_object(dictionary! {"U" => action}),
        "AF" => {
            let bytes = source.add_object(Stream::new(
                dictionary! {"Type" => "EmbeddedFile"},
                vec![1; MAX_RECOVERY_BYTES + 1],
            ));
            let spec = source.add_object(dictionary!{"Type" => "Filespec", "F" => text_object("file"), "EF" => dictionary!{"F" => bytes}});
            source.add_object(vec![Object::Reference(spec)])
        }
        _ => action,
    };
    let root = source.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "P" => page,
        "NM" => text_object("box"), "Contents" => text_object("Label"),
        "Rect" => vec![10.into(),20.into(),90.into(),50.into()],
        "DA" => Object::string_literal("/Helv 12 Tf 0 g")
    });
    source.get_dictionary_mut(root).unwrap().set(key, value);
    set_annots(&mut source, page, &[root]);
    (source, root, value)
}

#[test]
fn moving_a_label_without_a_normal_appearance_supplies_one() {
    let (source, root, _) = label_with_page_action("A");
    assert!(!source.get_dictionary(root).unwrap().has(b"AP"));
    let plan = serde_json::json!({
        "pageIndex":0, "stableKey":"box", "annotationId":format_pdf_object_ref(root),
        "text":"Label", "rect":[60,30,140,60], "rotation":0, "fontSize":12, "color":[0,0,0]
    });
    let changes = NativeMutationsFile {
        text_boxes: vec![serde_json::from_value(plan).unwrap()],
        ..Default::default()
    };
    for append in [false, true] {
        let saved = recovery_save(source.clone(), &changes, append);
        let moved = saved.get_dictionary(root).unwrap();
        assert_eq!(parse_rect(moved.get(b"Rect").unwrap()).unwrap().x1, 60.);
        assert!(has_valid_normal_appearance(&saved, moved));
    }
}

#[test]
fn moved_label_keeps_document_actions_and_associated_files() {
    for key in ["A", "AA", "AF"] {
        let (mut source, root, value) = label_with_page_action(key);
        let bytes = saved_bytes(&mut source);
        let parsed = collect_parsed_annotations(&source, "").unwrap();
        let PdfAnnotationParseEntry::TextBox(label) = &parsed[0] else {
            panic!("{parsed:?}")
        };
        assert!(!label.read_only);
        for keep_paint in [false, true] {
            let mut plan = serde_json::json!({
                "pageIndex":0, "stableKey":"box", "annotationId":format_pdf_object_ref(root),
                "text":"Label","rect":[60,30,140,60],"rotation":0,"fontSize":12,"color":[0,0,0]
            });
            if keep_paint {
                plan["originalAppearance"] = label.recovery_data.as_ref().map_or_else(
                    || serde_json::json!({"sourceAnnotationId":format_pdf_object_ref(root)}),
                    |data| serde_json::json!({"recoveryData":data}),
                );
            }
            let mut changes = NativeMutationsFile {
                text_boxes: vec![serde_json::from_value(plan).unwrap()],
                ..Default::default()
            };
            if keep_paint && label.recovery_data.is_none() {
                hydrate_text_box_original_appearances_from_source(
                    &mut changes.text_boxes,
                    SourcePdf::open(bytes.as_slice(), bytes.len() as u64).unwrap(),
                )
                .unwrap();
            }
            for append in [false, true] {
                let saved = recovery_save(source.clone(), &changes, append);
                let moved = saved.get_dictionary(root).unwrap();
                assert_eq!(
                    moved.get(key.as_bytes()).unwrap().as_reference().unwrap(),
                    value
                );
                assert_eq!(parse_rect(moved.get(b"Rect").unwrap()).unwrap().x1, 60.);
            }
        }
    }
}

#[test]
fn uncopyable_label_paint_allows_only_a_live_translation() {
    let (mut source, root, action) = label_with_page_action("Private");
    let page = source.get_pages()[&1];
    let ink = b"q 0.25 g 0 0 70 10 re f Q";
    let big = source.add_object(Stream::new(
        dictionary! {},
        vec![42; MAX_RECOVERY_BYTES + 1],
    ));
    let form = source.add_object(Stream::new(dictionary!{
        "Type" => "XObject","Subtype" => "Form","BBox" => vec![0.into(),0.into(),80.into(),30.into()],
        "Resources" => dictionary! {"Extra" => big}
    }, ink.to_vec()));
    source
        .get_dictionary_mut(root)
        .unwrap()
        .set("AP", dictionary! {"N" => form});
    let note = source.add_object(dictionary! {
        "Type" => "Annot","Subtype" => "Text","Contents" => text_object("before"),
        "Rect" => vec![5.into(),60.into(),25.into(),80.into()], "P" => page
    });
    set_annots(&mut source, page, &[root, note]);
    let bytes = saved_bytes(&mut source);
    let plan = serde_json::json!({
        "pageIndex":0, "stableKey":"box", "annotationId":format_pdf_object_ref(root),
        "text":"Label","rect":[60,30,140,60],"rotation":0,"fontSize":12,"color":[0,0,0],
        "originalAppearance":{"sourceAnnotationId":format_pdf_object_ref(root)}
    });
    let mut changes = NativeMutationsFile {
        text_boxes: vec![serde_json::from_value(plan).unwrap()],
        ..Default::default()
    };
    let hydrate = |boxes: &mut Vec<TextBoxMutation>| {
        hydrate_text_box_original_appearances_from_source(
            boxes,
            SourcePdf::open(bytes.as_slice(), bytes.len() as u64).unwrap(),
        )
    };
    changes.text_boxes.push(
        serde_json::from_value(serde_json::json!({
            "pageIndex":1,"stableKey":"other","text":"New reader text",
            "rect":[10,20,180,60],"rotation":0,"fontSize":12,"color":[0,0,0]
        }))
        .unwrap(),
    );
    changes.updates.push(NoteTextUpdate {
        object_number: note.0, generation_number: note.1, text: "Updated note".into(),
    });
    let original = changes.text_boxes[0].original_appearance.take();
    for x in [60., 10.0005] {
        changes.text_boxes[0].rect = [x, 20., x + 80., 50.];
        for append in [false, true] {
            let saved = recovery_save(source.clone(), &changes, append);
            let parsed = collect_parsed_annotations(&saved, "").unwrap();
            for text in ["Label", "New reader text"] {
                assert!(parsed.iter().any(|entry| matches!(entry, PdfAnnotationParseEntry::TextBox(label) if label.text == text)));
            }
            let moved = saved.get_dictionary(root).unwrap();
            let ap = moved.get(b"AP").unwrap().as_dict().unwrap();
            assert_eq!(ap.get(b"N").unwrap().as_reference().unwrap(), form);
            assert_eq!(saved.get_object(form).unwrap().as_stream().unwrap().content.as_slice(), ink);
            assert_eq!(moved.get(b"Private").unwrap().as_reference().unwrap(), action);
            assert!((parse_rect(moved.get(b"Rect").unwrap()).unwrap().x1 - x).abs() < 0.001);
            let contents = saved.get_dictionary(note).unwrap().get(b"Contents").unwrap();
            assert_eq!(pdf_string_to_text(contents).as_deref(), Some("Updated note"));
        }
    }
    changes.text_boxes[0].original_appearance = original;
    let modified = "D:20260908120000Z";
    source
        .get_dictionary_mut(root)
        .unwrap()
        .set("Contents", text_object("Edited"));
    assert!(hydrate(&mut changes.text_boxes).is_err());
    assert!(apply_native_mutations(&mut source, &changes, modified).is_err());
    assert_eq!(changes.text_boxes[1].text, "New reader text");
    let contents = source.get_dictionary(root).unwrap().get(b"Contents").unwrap();
    assert_eq!(pdf_string_to_text(contents).as_deref(), Some("Edited"));
    changes.text_boxes[0].annotation_id = None;
    assert!(hydrate(&mut changes.text_boxes).is_err());
}

#[test]
fn saved_deletion_undo_restores_label_layer_but_not_a_stale_structure_index() {
    let (mut source, page) = create_test_document();
    let group = register_label_group(&mut source);
    let layer = source.add_object(dictionary! {
        "Type" => "OCMD", "OCGs" => vec![Object::Reference(group)], "P" => "AllOff"
    });
    let root = source.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "P" => page, "OC" => layer, "StructParent" => 17,
        "NM" => text_object("box"), "Contents" => text_object("Label"),
        "Rect" => vec![10.into(),20.into(),90.into(),50.into()], "DA" => Object::string_literal("/Helv 12 Tf 0 g")
    });
    set_annots(&mut source, page, &[root]);
    let parsed = collect_parsed_annotations(&source, "").unwrap();
    let PdfAnnotationParseEntry::TextBox(label) = &parsed[0] else {
        panic!("{parsed:?}")
    };
    let delete = NativeMutationsFile {
        deletes: vec![AnnotationDelete {
            page_index: 0,
            object_number: Some(root.0),
            generation_number: Some(root.1),
            stable_key: None,
            created_at: None,
        }],
        ..Default::default()
    };
    let plan = serde_json::json!({"pageIndex":0,"stableKey":"box","text":"Label","rect":[10,20,90,50],
        "rotation":0,"fontSize":12,"color":[0,0,0],"originalAppearance":{"recoveryData":label.recovery_data}});
    let undo = NativeMutationsFile {
        text_boxes: vec![serde_json::from_value(plan).unwrap()],
        ..Default::default()
    };
    for append in [false, true] {
        let deleted = recovery_save(source.clone(), &delete, append);
        assert!(get_page_annots(&deleted, page).unwrap().is_empty());
        let saved = recovery_save(deleted, &undo, append);
        let id = get_page_annots(&saved, page).unwrap()[0]
            .as_reference()
            .unwrap();
        let restored = saved.get_dictionary(id).unwrap();
        assert!(!restored.has(b"StructParent"));
        let layer = saved.resolved(restored.get(b"OC").unwrap()).unwrap().as_dict().unwrap();
        assert_eq!(layer.get(b"P").unwrap().as_name().unwrap(), b"AllOff");
        validate_text_box_recovery(&saved, &source, root, id).unwrap();
    }
}

#[test]
fn moving_a_label_from_an_old_snapshot_does_not_write_an_orphan_layer() {
    let (mut source, page) = create_test_document();
    let group = register_label_group(&mut source);
    let root = source.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "P" => page, "OC" => group,
        "NM" => text_object("box"), "Contents" => text_object("Label"),
        "Rect" => vec![10.into(),20.into(),90.into(),50.into()], "DA" => Object::string_literal("/Helv 12 Tf 0 g")
    });
    set_annots(&mut source, page, &[root]);
    // The old record carried the group in the graph.
    let old = capture_note_recovery(&source, (root, 0), &Default::default(), MAX_RECOVERY_BYTES).unwrap();
    let plan = serde_json::json!({"pageIndex":0,"stableKey":"box","annotationId":format_pdf_object_ref(root),
        "text":"Label","rect":[60,30,140,60],"rotation":0,"fontSize":12,"color":[0,0,0],"originalAppearance":{"recoveryData":old}});
    let changes = NativeMutationsFile {
        text_boxes: vec![serde_json::from_value(plan).unwrap()],
        ..Default::default()
    };
    for append in [false, true] {
        let saved = recovery_save(source.clone(), &changes, append);
        let groups = saved
            .objects
            .iter()
            .filter_map(|(id, obj)| {
                (obj.as_dict().ok()?.get(b"Type").ok()?.as_name().ok()? == b"OCG").then_some(*id)
            })
            .collect::<Vec<_>>();
        assert_eq!(groups, [group]);
        let moved = saved.get_dictionary(root).unwrap();
        assert_eq!(moved.get(b"OC").unwrap().as_reference().unwrap(), group);
    }
}

#[test]
fn comment_thread_survives_saved_markup_deletion_and_reopen() {
    for append in [false, true] {
        let (mut doc, first, second) = two_page_document();
        let rc = Object::string_literal("<p>Passage</p>");
        let popup = doc.add_object(dictionary! {
            "Subtype" => "Popup", "P" => first, "RC" => rc.clone(),
            "Rect" => vec![20.into(), 20.into(), 80.into(), 80.into()],
        });
        let root = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Highlight", "P" => first, "Popup" => popup,
            "NM" => Object::string_literal("thread"), "Contents" => Object::string_literal("Passage"),
            "RC" => rc.clone(), "Rect" => vec![20.into(), 20.into(), 90.into(), 40.into()],
        });
        doc.get_dictionary_mut(popup).unwrap().set("Parent", root);
        let reply = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "IRT" => root, "P" => first,
            "T" => Object::string_literal("Reviewer"), "Contents" => Object::string_literal("First"),
            "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
        });
        let paint = b"0 0 1 rg 0 0 20 20 re f";
        let appearance = doc.add_object(Stream::new(dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
        }, paint.to_vec()));
        let child = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "IRT" => reply, "P" => second,
            "T" => Object::string_literal("Editor"), "Contents" => Object::string_literal("Second"),
            "Rect" => vec![20.into(), 20.into(), 40.into(), 40.into()], "AP" => dictionary! {"N" => appearance},
        });
        set_annots(&mut doc, first, &[root, popup, reply]);
        set_annots(&mut doc, second, &[child]);
        let bytes = saved_bytes(&mut doc);
        let report = annotation_parse_from_source(&bytes[..], bytes.len() as u64, 1 << 20).unwrap();
        let chunk: serde_json::Value =
            serde_json::from_slice(report.split(|b| *b == b'\n').nth(1).unwrap()).unwrap();
        let saved = &chunk["entries"][0];
        assert_eq!(saved["kind"], "highlight", "{saved}");
        assert_eq!(saved["replies"].as_array().unwrap().len(), 2);
        let deleted = recovery_save(
            doc,
            &NativeMutationsFile {
                deletes: vec![AnnotationDelete {
                    page_index: 0,
                    object_number: Some(root.0),
                    generation_number: Some(root.1),
                    stable_key: Some("thread".into()),
                    created_at: None,
                }],
                ..Default::default()
            },
            append,
        );
        assert!(collect_parsed_annotations(&deleted, "").unwrap().is_empty());
        assert!(
            saved["recoveryData"].is_string(),
            "Undo needs the thread after Save"
        );
        for text in ["Passage", "", "Edited"] {
            let hint = serde_json::from_value(serde_json::json!({
                "subtype": "Highlight", "pageIndex": 0, "appAnnotationId": "thread", "source": "editor",
                "markerRect": saved["quadPoints"][0], "markupGeometry": saved["quadPoints"],
                "color": saved["color"], "opacity": saved["opacity"], "contents": text,
                "recoveryData": saved["recoveryData"],
            })).unwrap();
            let reopened = recovery_save(
                deleted.clone(),
                &NativeMutationsFile {
                    markup: Some(MarkupMutation { hints: vec![hint] }),
                    ..Default::default()
                },
                append,
            );
            let parsed = collect_parsed_annotations(&reopened, "").unwrap();
            let [PdfAnnotationParseEntry::Highlight(mark)] = parsed.as_slice() else {
                panic!("{parsed:?}")
            };
            assert_eq!(mark.contents, text);
            assert_eq!(
                mark.replies
                    .iter()
                    .map(|r| (r.author.as_deref(), r.contents.as_str()))
                    .collect::<Vec<_>>(),
                [(Some("Reviewer"), "First"), (Some("Editor"), "Second")]
            );
            let new_root = (mark.object_number as u32, mark.generation_number as u16);
            assert_ne!(new_root, root);
            let parent = reopened.get_dictionary(new_root).unwrap();
            let popup = reopened
                .get_dictionary(parent.get(b"Popup").unwrap().as_reference().unwrap())
                .unwrap();
            assert_eq!(
                popup.get(b"Parent").unwrap().as_reference().unwrap(),
                new_root
            );
            for annot in [parent, popup] {
                assert_eq!(annot.get(b"RC").ok(), (text == "Passage").then_some(&rc));
            }
            let first_refs = get_page_annots(&reopened, first).unwrap();
            let second_refs = get_page_annots(&reopened, second).unwrap();
            assert_eq!((first_refs.len(), second_refs.len()), (3, 1));
            let nested = reopened
                .get_dictionary(second_refs[0].as_reference().unwrap())
                .unwrap();
            assert_eq!(nested.get(b"P").unwrap().as_reference().unwrap(), second);
            let reply = nested.get(b"IRT").unwrap();
            assert!(first_refs.contains(reply));
            assert_eq!(
                reopened
                    .get_dictionary(reply.as_reference().unwrap())
                    .unwrap()
                    .get(b"IRT")
                    .unwrap()
                    .as_reference()
                    .unwrap(),
                new_root
            );
            let ap = nested
                .get(b"AP")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"N")
                .unwrap()
                .as_reference()
                .unwrap();
            assert_eq!(
                reopened
                    .get_object(ap)
                    .unwrap()
                    .as_stream()
                    .unwrap()
                    .content,
                paint
            );
        }
    }
}

#[test]
fn comment_thread_rich_only_text_is_never_edited_as_an_empty_string() {
    for subtype in ["FreeText", "Highlight", "Text"] {
        for location in ["root", "inline", "indirect"] {
            for case in ["missing", "null", "indirect null", "empty", "dangling"] {
                let (mut doc, page, id) = create_test_markup_pdf(subtype);
                let null = doc.add_object(Object::Null);
                let rc = Object::string_literal("<p>Keep this</p>");
                let popup = dictionary! { "Subtype" => "Popup", "RC" => rc.clone() };
                let indirect = doc.add_object(popup.clone());
                let dict = doc.get_dictionary_mut(id).unwrap();
                dict.set("DA", Object::string_literal("/Helv 12 Tf 0 0 0 rg"));
                match location {
                    "root" => dict.set("RC", rc),
                    "inline" => dict.set("Popup", popup),
                    _ => dict.set("Popup", indirect),
                }
                match case {
                    "missing" => (),
                    "null" => dict.set("Contents", Object::Null),
                    "indirect null" => dict.set("Contents", null),
                    "empty" => dict.set("Contents", Object::string_literal("")),
                    _ => dict.set("Contents", Object::Reference((9999, 0))),
                }
                set_annots(&mut doc, page, &[id]);
                let parsed = collect_parsed_annotations(&doc, "").unwrap();
                assert!(
                    matches!(parsed.as_slice(), [PdfAnnotationParseEntry::Foreign(_)])
                        || matches!(parsed.as_slice(), [PdfAnnotationParseEntry::Note(note)] if note.read_only),
                    "{subtype} {case} {location}: {parsed:?}"
                );
            }
        }
    }
}

#[test]
fn comment_thread_popup_rich_text_follows_its_parent_on_edit_and_restore() {
    for inline in [false, true] {
        for append in [false, true] {
            let (mut doc, page) = create_test_document();
            let old = doc.add_object(Object::string_literal("hello"));
            let rc = Object::string_literal("<p>hello</p>");
            let popup = dictionary! { "Subtype" => "Popup", "RC" => rc.clone(), "P" => page };
            let popup = if inline {
                Object::Dictionary(popup)
            } else {
                Object::Reference(doc.add_object(popup))
            };
            let root = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Text", "Contents" => old, "RC" => rc.clone(), "Popup" => popup,
                "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
            });
            set_annots(&mut doc, page, &[root]);
            let parsed = collect_parsed_annotations(&doc, "").unwrap();
            let PdfAnnotationParseEntry::Note(original) = &parsed[0] else {
                panic!("expected note")
            };
            for text in ["hello", "", "new"] {
                for restore in [false, true] {
                    let mut note = binding_note();
                    note.text = text.into();
                    note.recovery_data = original.recovery_data.clone();
                    let (input, mutations) = if restore {
                        (
                            create_test_document().0,
                            NativeMutationsFile {
                                notes: vec![note],
                                ..Default::default()
                            },
                        )
                    } else {
                        (
                            doc.clone(),
                            NativeMutationsFile {
                                updates: vec![NoteTextUpdate {
                                    object_number: root.0,
                                    generation_number: root.1,
                                    text: text.into(),
                                }],
                                ..Default::default()
                            },
                        )
                    };
                    let saved = recovery_save(input, &mutations, append);
                    let id = get_page_annots(&saved, page)
                        .unwrap()
                        .into_iter()
                        .map(|a| a.as_reference().unwrap())
                        .find(|id| annotation_subtype(saved.get_dictionary(*id).unwrap()) == "text")
                        .unwrap();
                    let parent = saved.get_dictionary(id).unwrap();
                    let popup = resolve_optional(&saved, parent, b"Popup")
                        .unwrap()
                        .unwrap()
                        .as_dict()
                        .unwrap();
                    for dict in [parent, popup] {
                        assert_eq!(
                            dict.get(b"RC").ok(),
                            (text == "hello").then_some(&rc),
                            "inline {inline}, restore {restore}, append {append}, text {text:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn comment_thread_indirect_subtypes_and_an_identical_survivor_restore_separately() {
    for append in [false, true] {
        let (mut doc, page, first) = create_test_markup_pdf("Highlight");
        let subtype = doc.add_object(Object::Name(b"Highlight".to_vec()));
        let reply_type = doc.add_object(Object::Name(b"Text".to_vec()));
        let mark = doc.get_dictionary_mut(first).unwrap();
        mark.set("NM", Object::string_literal("N"));
        mark.set("Subtype", subtype);
        let mut twin = mark.clone();
        twin.set("Subtype", Object::Name(b"Highlight".to_vec()));
        let second = doc.add_object(twin);
        let mut ids = Vec::new();
        for (root, answer) in [(first, "A"), (second, "B")] {
            let reply = doc.add_object(dictionary! {
                "Subtype" => reply_type, "IRT" => root, "Contents" => Object::string_literal(answer),
                "Rect" => vec![10.into(),10.into(),20.into(),20.into()],
            });
            ids.extend([root,reply]);
        }
        set_annots(&mut doc, page, &ids);
        let parsed = collect_parsed_annotations(&doc, "").unwrap();
        let PdfAnnotationParseEntry::Highlight(mark) = &parsed[0] else {panic!("{parsed:?}")};
        let saved = recovery_save(doc, &NativeMutationsFile {deletes:vec![AnnotationDelete {
            page_index:0, object_number:Some(first.0), generation_number:Some(first.1), stable_key:None, created_at:None,
        }],..Default::default()}, append);
        let hint = serde_json::from_value(serde_json::json!({
            "subtype":"Highlight", "pageIndex":0, "appAnnotationId":"N", "source":"editor",
            "markerRect":mark.quad_points[0], "markupGeometry":mark.quad_points,
            "color":mark.color, "opacity":mark.opacity, "contents":mark.contents,
            "recoveryData":mark.recovery_data.as_ref().unwrap(),
        })).unwrap();
        let restored = recovery_save(saved, &NativeMutationsFile {markup:Some(MarkupMutation {hints:vec![hint]}),..Default::default()}, append);
        let parsed = collect_parsed_annotations(&restored, "").unwrap();
        assert_eq!(parsed.len(),2);
        for (entry, name, answer) in [(&parsed[0],"N","B"),(&parsed[1],"N-1","A")] {
            let PdfAnnotationParseEntry::Highlight(mark) = entry else {panic!("{entry:?}")};
            assert_eq!(mark.name,name);
            assert_eq!(mark.replies[0].contents,answer);
        }
        let PdfAnnotationParseEntry::Highlight(mark) = &parsed[1] else { unreachable!() };
        let edit = serde_json::from_value(serde_json::json!({
            "subtype":"Highlight", "pageIndex":0, "appAnnotationId":"N", "source":"editor",
            "annotationId":format!("{} {} R", mark.object_number, mark.generation_number),
            "markerRect":mark.quad_points[0], "markupGeometry":mark.quad_points, "contents":"Edited",
        })).unwrap();
        let edited = recovery_save(restored, &NativeMutationsFile {
            markup:Some(MarkupMutation { hints:vec![edit] }), ..Default::default()
        }, append);
        let parsed = collect_parsed_annotations(&edited, "").unwrap();
        for (entry, text, reply) in [(&parsed[0], "", "B"), (&parsed[1], "Edited", "A")] {
            let PdfAnnotationParseEntry::Highlight(mark) = entry else { panic!("{entry:?}") };
            assert_eq!(mark.contents, text);
            assert_eq!(mark.replies[0].contents, reply);
        }
    }
}

fn reviewed_highlights(count: usize, paint_bytes: usize, shared_popup: bool) -> Document {
    let (mut doc, page) = create_test_document();
    let paint = doc.add_object(Stream::new(dictionary! {
        "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(),0.into(),20.into(),20.into()],
    }, vec![b' '; paint_bytes]));
    let popup = doc.add_object(dictionary! {"Subtype" => "Popup"});
    let mut ids = Vec::new();
    for index in 0..count {
        let root = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Highlight", "NM" => Object::string_literal(format!("mark-{index}")),
            "Rect" => vec![20.into(),20.into(),100.into(),50.into()], "C" => vec![1.into(),1.into(),0.into()],
        });
        if shared_popup {
            doc.get_dictionary_mut(root).unwrap().set("Popup", popup);
            doc.get_dictionary_mut(popup).unwrap().set("Parent", root);
        }
        let reply = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "IRT" => root, "Contents" => Object::string_literal(format!("answer-{index}")),
            "Rect" => vec![10.into(),10.into(),20.into(),20.into()], "AP" => dictionary!{"N" => paint},
        });
        ids.extend([root, reply]);
    }
    set_annots(&mut doc, page, &ids);
    doc
}

#[test]
fn comment_thread_unrecoverable_graphs_remain_readable_and_protected() {
    // Sixteen 1000 KiB appearances fit, the seventeenth crosses the document limit.
    for (count, bytes, shared, admitted) in [(17, 1000 * 1024, false, 16), (1, 1024 * 1024, false, 0), (2, 64, true, 0)] {
        let doc = reviewed_highlights(count, bytes, shared);
        let mut seen = 0;
        let scan = scan_parsed_annotations(&doc, "", None, |entry| {
            let PdfAnnotationParseEntry::Highlight(mark) = entry else { panic!("thread disappeared") };
            assert_eq!(mark.replies[0].contents, format!("answer-{seen}"));
            assert_eq!(mark.recovery_data.is_some(), seen < admitted);
            seen += 1;
            Ok(())
        }).unwrap();
        assert_eq!(seen, count);
        assert!(scan.unreadable_pages.is_empty());
        assert_eq!(scan.locked_reply_parents.len(), count - admitted);
    }
}

#[test]
fn comment_thread_six_hundred_reviewed_highlights_delete_and_restore() {
    let mut doc = reviewed_highlights(600, 2400, false);
    let bytes = saved_bytes(&mut doc);
    let side = annotation_parse_from_source(&bytes[..], bytes.len() as u64, 256 << 20).unwrap();
    assert_eq!(std::str::from_utf8(&side).unwrap().matches("\"recoveryData\"").count(), 600);
    let mut deletes = Vec::new();
    let mut hints = Vec::new();
    let scan = scan_parsed_annotations(&doc, "", None, |entry| {
        let PdfAnnotationParseEntry::Highlight(mark) = entry else { panic!("missing highlight") };
        let data = mark.recovery_data.unwrap();
        assert!((2700..3600).contains(&(data.len()/2)));
        deletes.push(AnnotationDelete {
            page_index: 0, object_number: Some(mark.object_number as u32),
            generation_number: Some(mark.generation_number as u16), stable_key: None, created_at: None,
        });
        hints.push(serde_json::from_value(serde_json::json!({
            "subtype":"Highlight", "pageIndex":0, "appAnnotationId":mark.name, "source":"editor",
            "markerRect":mark.quad_points[0], "markupGeometry":mark.quad_points,
            "color":mark.color, "opacity":mark.opacity, "contents":mark.contents, "recoveryData":data,
        })).unwrap());
        Ok(())
    }).unwrap();
    assert_eq!(deletes.len(), 600);
    assert!(scan.locked_reply_parents.is_empty());
    let deleted = recovery_save(doc, &NativeMutationsFile { deletes, ..Default::default() }, false);
    assert!(collect_parsed_annotations(&deleted, "").unwrap().is_empty());
    let restored = recovery_save(deleted, &NativeMutationsFile {
        markup: Some(MarkupMutation { hints }), ..Default::default()
    }, false);
    let entries = collect_parsed_annotations(&restored, "").unwrap();
    assert_eq!(entries.len(), 600);
    for (index, entry) in entries.iter().enumerate() {
        let PdfAnnotationParseEntry::Highlight(mark) = entry else { panic!("missing restored highlight") };
        assert_eq!(mark.name, format!("mark-{index}"));
        assert_eq!(mark.replies[0].contents, format!("answer-{index}"));
    }
}
