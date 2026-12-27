struct RemovePdfFilesOnDrop<const N: usize>([PathBuf; N]);

impl<const N: usize> Drop for RemovePdfFilesOnDrop<N> {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = remove_file(path);
        }
    }
}

#[test]
fn long_pasted_note_round_trips_in_a_single_pdf_text_string() {
    let mut dict = Dictionary::new();
    let minutes = "Minutes of the meeting, pasted in full. ".repeat(1_500);
    for text in [minutes.clone(), format!("{minutes}終")] {
        set_annotation_dict_contents(&mut dict, &text, "D:20260609123456Z");
        let contents = dict.get(b"Contents").unwrap();
        assert_eq!(pdf_string_to_text(contents).as_deref(), Some(text.as_str()));
        if text.is_ascii() {
            assert_eq!(contents.as_str().unwrap(), text.as_bytes());
        } else {
            assert_eq!(contents.as_str().unwrap(), encode_pdf_text_string(&text));
        }
    }
}

#[test]
fn formatted_text_stays_with_the_same_text_and_goes_with_another() {
    let same = "first line\nsecond line";
    let other = "first line\nanother line";
    for (contents, text, kept) in [
        (Some(Object::string_literal("first line\rsecond line")), same, true),
        (Some(Object::string_literal("first line\r\nsecond line")), same, true),
        (Some(Object::string_literal("first line\nsecond line")), other, false),
        (Some(Object::string_literal("first line")), "", false),
        (Some(Object::string_literal("")), "", true),
        (None, "", true),
        (None, other, false),
        (Some(Object::Null), "", true),
        // A text that cannot be read is not an empty one.
        (Some(Object::Integer(7)), "", false),
        (Some(Object::Reference((999, 0))), "", false),
    ] {
        let mut dict = dictionary! { "RC" => Object::string_literal("<p>formatted</p>") };
        if let Some(contents) = contents.clone() {
            dict.set("Contents", contents);
        }
        set_annotation_dict_contents(&mut dict, text, "D:20260609123456Z");
        assert_eq!(dict.has(b"RC"), kept, "{contents:?} -> {text:?}");
        assert_eq!(pdf_string_to_text(dict.get(b"Contents").unwrap()).as_deref(), Some(text));
    }
}

#[test]
fn formatted_text_is_compared_with_a_text_stored_as_an_object_of_its_own() {
    for (text, kept) in [("old text", true), ("new text", false)] {
        let mut document = Document::with_version("1.7");
        let contents_id = document.add_object(Object::string_literal("old text"));
        let popup_id = document.add_object(dictionary! {
            "Subtype" => "Popup",
            "Contents" => contents_id,
            "RC" => Object::string_literal("<p>old text</p>"),
        });
        let target_id = document.add_object(dictionary! {
            "Subtype" => "Text",
            "Contents" => contents_id,
            "RC" => Object::string_literal("<p>old text</p>"),
            "Popup" => popup_id,
        });
        update_annotation_text_by_ref(&mut document, target_id, text, "D:20260609123456Z").unwrap();
        for id in [target_id, popup_id] {
            let annotation = document.get_dictionary(id).unwrap();
            assert_eq!(annotation.has(b"RC"), kept, "{text}");
            assert_eq!(string_bytes(&document, id, b"Contents"), encode_pdf_text_string(text));
        }
        let shared = document.get_object(contents_id).unwrap();
        assert_eq!(pdf_string_to_text(shared).as_deref(), Some("old text"));
    }
}

#[test]
fn formatted_text_of_an_inline_popup_is_compared_with_a_text_stored_as_an_object_of_its_own() {
    for (old, text, kept) in [
        (Some(Object::string_literal("old text")), "old text", true),
        (Some(Object::string_literal("old text")), "new text", false),
        (Some(Object::string_literal("old text")), "", false),
        (Some(Object::string_literal("")), "", true),
        (Some(Object::Null), "", true),
        (None, "", true),
        (Some(Object::Integer(7)), "", false),
    ] {
        let mut document = Document::with_version("1.7");
        let contents_id = document.new_object_id();
        if let Some(old) = old.clone() {
            document.set_object(contents_id, old);
        }
        let target_id = document.add_object(dictionary! {
            "Subtype" => "Text",
            "Contents" => contents_id,
            "RC" => Object::string_literal("<p>formatted</p>"),
            "Popup" => dictionary! {
                "Subtype" => "Popup",
                "Contents" => contents_id,
                "RC" => Object::string_literal("<p>formatted</p>"),
            },
        });
        update_annotation_text_by_ref(&mut document, target_id, text, "D:20260609123456Z").unwrap();
        let note = document.get_dictionary(target_id).unwrap();
        let popup = note.get(b"Popup").unwrap().as_dict().unwrap();
        for annotation in [note, popup] {
            assert_eq!(annotation.has(b"RC"), kept, "{old:?} -> {text:?}");
            let written = pdf_string_to_text(annotation.get(b"Contents").unwrap());
            assert_eq!(written.as_deref(), Some(text));
        }
        assert_eq!(document.get_object(contents_id).ok(), old.as_ref(), "the shared text stays");
    }
}

#[test]
fn updates_note_text_on_target_and_popup() {
    let mut document = Document::with_version("1.7");
    let popup_id = document.add_object(dictionary! {
        "Subtype" => "Popup",
        "Contents" => Object::string_literal("old popup"),
    });
    let target_id = document.add_object(dictionary! {
        "Subtype" => "FreeText",
        "Contents" => Object::string_literal("old target"),
        "Popup" => popup_id,
    });

    update_annotation_text_by_ref(
        &mut document,
        target_id,
        "hello \u{1F642}",
        "D:20260609123456+03'00'",
    )
    .unwrap();

    assert_eq!(
        string_bytes(&document, target_id, b"Contents"),
        encode_pdf_text_string("hello \u{1F642}")
    );
    assert_eq!(
        string_bytes(&document, popup_id, b"Contents"),
        encode_pdf_text_string("hello \u{1F642}")
    );
    assert_eq!(
        string_bytes(&document, target_id, b"M"),
        b"D:20260609123456+03'00'".to_vec()
    );
}

#[test]
fn updates_popup_parent_when_target_is_popup() {
    let mut document = Document::with_version("1.7");
    let parent_id = document.add_object(dictionary! {
        "Subtype" => "Text",
        "Contents" => Object::string_literal("old parent"),
    });
    let popup_id = document.add_object(dictionary! {
        "Subtype" => "Popup",
        "Contents" => Object::string_literal("old popup"),
        "Parent" => parent_id,
    });

    update_annotation_text_by_ref(&mut document, popup_id, "edited", "D:20260609123456Z").unwrap();

    assert_eq!(
        string_bytes(&document, popup_id, b"Contents"),
        encode_pdf_text_string("edited")
    );
    assert_eq!(
        string_bytes(&document, parent_id, b"Contents"),
        encode_pdf_text_string("edited")
    );
}

fn create_note_geometry_document() -> (Document, ObjectId, ObjectId, ObjectId) {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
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

    let popup_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
        "P" => page_id,
        "Rect" => vec![10.into(), 60.into(), 40.into(), 90.into()],
    });
    let target_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "P" => page_id,
        "Rect" => vec![10.into(), 60.into(), 40.into(), 90.into()],
        "Popup" => popup_id,
        "Contents" => Object::string_literal("note"),
    });
    document
        .get_dictionary_mut(popup_id)
        .unwrap()
        .set("Parent", Object::Reference(target_id));
    document.get_dictionary_mut(page_id).unwrap().set(
        "Annots",
        vec![Object::Reference(target_id), Object::Reference(popup_id)],
    );

    (document, page_id, target_id, popup_id)
}

#[test]
fn saves_a_changed_note_whose_popup_names_no_parent_but_not_a_foreign_one() {
    let save = |parent: Option<ObjectId>| {
        let (mut document, _page_id, target_id, popup_id) = create_note_geometry_document();
        let popup = document.get_dictionary_mut(popup_id).unwrap();
        match parent {
            Some(id) => popup.set("Parent", Object::Reference(id)),
            None => drop(popup.remove(b"Parent")),
        }
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        let mutations = NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                text: "changed".to_string(),
                text_changed: None,
            }],
            geometry_updates: vec![NoteGeometryUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                page_index: 0,
                marker_rect: MarkerRect {
                    left: 0.6,
                    top: 0.25,
                    width: 0.15,
                    height: 0.12,
                },
                color: None,
                open: None,
            }],
            ..NativeMutationsFile::default()
        };
        append_native_mutations_to_bytes(&bytes, &mutations, "D:20260831124500Z")
            .map(|saved| (Document::load_mem(&saved.data).unwrap(), target_id, popup_id))
            .map_err(|error| error.to_string())
    };

    let (saved, target_id, popup_id) = save(None).unwrap();
    let note = saved.get_dictionary(target_id).unwrap();
    assert_eq!(
        pdf_string_to_text(note.get(b"Contents").unwrap()),
        Some("changed".to_string())
    );
    assert_eq!(
        note.get(b"Rect").unwrap(),
        saved.get_dictionary(popup_id).unwrap().get(b"Rect").unwrap()
    );
    assert!(save(Some((1, 0))).is_err());
}

/// The app takes a rectangle for one on the page when it misses the edge by up to 1e-9.
#[test]
fn saves_a_note_or_highlight_dragged_to_the_very_page_edge() {
    let (mut document, _page_id, target_id, _popup_id) = create_note_geometry_document();
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    let over = 9e-10;
    let edge = serde_json::json!({
        "left": 0.96, "top": 0.93, "width": 0.04 + over, "height": 0.07 + over,
    });
    let mutations: NativeMutationsFile = serde_json::from_value(serde_json::json!({
        "notes": [{
            "pageIndex": 0, "stableKey": "edge-note", "text": "new", "markerRect": edge,
        }],
        "geometryUpdates": [{
            "objectNumber": target_id.0, "generationNumber": target_id.1, "pageIndex": 0,
            "markerRect": edge,
        }],
        "markup": {"hints": [{
            "source": "editor", "subtype": "Highlight", "pageIndex": 0,
            "appAnnotationId": "edge-highlight", "color": "#ffff00",
            "markerRect": edge, "markupGeometry": [edge],
        }]},
    }))
    .unwrap();
    validate_text_notes(&mutations.notes).unwrap();
    validate_note_geometry_updates(&mutations.geometry_updates).unwrap();
    validate_markup_mutation(mutations.markup.as_ref().unwrap()).unwrap();
    let saved = append_native_mutations_to_bytes(&bytes, &mutations, "D:20260831124500Z").unwrap();
    let saved = Document::load_mem(&saved.data).unwrap();
    let ends = saved
        .objects
        .values()
        .filter_map(|object| object.as_dict().ok())
        .filter(|dict| {
            dict.get(b"Subtype").and_then(Object::as_name).is_ok_and(|name| {
                name == b"Text" || name == b"Highlight"
            })
        })
        .map(|dict| {
            let rect = dict.get(b"Rect").unwrap().as_array().unwrap();
            rect[2].as_float().unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(ends.len(), 3);
    assert!(ends.iter().all(|end| (199.0..=200.01).contains(end)), "{ends:?}");

    let outside = serde_json::json!({
        "notes": [{
            "pageIndex": 0, "stableKey": "outside", "text": "new",
            "markerRect": {"left": 0.96, "top": 0.5, "width": 0.05, "height": 0.05},
        }],
    });
    let outside: NativeMutationsFile = serde_json::from_value(outside).unwrap();
    assert!(validate_text_notes(&outside.notes).is_err());
}

#[test]
fn updates_note_geometry_timestamp_on_target_and_popup_for_full_rewrite() {
    let (mut document, _page_id, target_id, popup_id) = create_note_geometry_document();
    let modified_at = "D:20260831124500Z";

    apply_native_mutations(
        &mut document,
        &NativeMutationsFile {
            geometry_updates: vec![NoteGeometryUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                page_index: 0,
                marker_rect: MarkerRect {
                    left: 0.2,
                    top: 0.3,
                    width: 0.15,
                    height: 0.12,
                },
                color: Some(Some("#336699".to_string())),
                open: Some(true),
            }],
            ..NativeMutationsFile::default()
        },
        modified_at,
    )
    .unwrap();

    assert_eq!(
        pdf_string_to_text(document.get_dictionary(target_id).unwrap().get(b"M").unwrap()),
        Some(modified_at.to_string())
    );
    assert_eq!(
        pdf_string_to_text(document.get_dictionary(popup_id).unwrap().get(b"M").unwrap()),
        Some(modified_at.to_string())
    );
}

#[test]
fn saves_a_changed_note_whose_popup_is_not_in_the_file() {
    let (mut document, page_id, target_id, popup_id) = create_note_geometry_document();
    document.objects.remove(&popup_id);
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(target_id)]);

    let input_path = temp_pdf_path("note-missing-popup-input");
    let output_path = temp_pdf_path("note-missing-popup-output");
    let _cleanup = RemovePdfFilesOnDrop([input_path.clone(), output_path.clone()]);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    write(&input_path, &bytes).unwrap();
    write(&output_path, &bytes).unwrap();

    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                text: "changed".to_string(),
                text_changed: None,
            }],
            geometry_updates: vec![NoteGeometryUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                page_index: 0,
                marker_rect: MarkerRect {
                    left: 0.6,
                    top: 0.25,
                    width: 0.15,
                    height: 0.12,
                },
                color: None,
                open: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260831124500Z",
    )
    .unwrap();

    let saved = Document::load(&output_path).unwrap();
    let note = saved.get_dictionary(target_id).unwrap();
    assert_eq!(
        pdf_string_to_text(note.get(b"Contents").unwrap()),
        Some("changed".to_string())
    );
    let before = document.get_dictionary(target_id).unwrap();
    assert_ne!(note.get(b"Rect").unwrap(), before.get(b"Rect").unwrap());
}

#[test]
fn appends_imported_text_note_geometry_and_linked_popup_to_new_page() {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_one_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
    });
    let page_two_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
    });
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_one_id), Object::Reference(page_two_id)],
            "Count" => 2,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);

    let popup_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
        "P" => page_one_id,
        "Rect" => vec![10.into(), 60.into(), 40.into(), 90.into()],
    });
    let target_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "P" => page_one_id,
        "Rect" => vec![10.into(), 60.into(), 40.into(), 90.into()],
        "Popup" => popup_id,
        "Contents" => Object::string_literal("note"),
    });
    document
        .get_dictionary_mut(popup_id)
        .unwrap()
        .set("Parent", Object::Reference(target_id));
    // A FreeText's /C fills its box: its colour belongs to its DA.
    let label_id = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "P" => page_one_id,
        "Rect" => vec![50.into(), 10.into(), 150.into(), 40.into()], "Contents" => Object::string_literal("label"),
        "DA" => Object::string_literal("/Helv 12 Tf 0 0 0 rg"), "C" => vec![1.into(), 1.into(), 0.85.into()],
    });
    document.get_dictionary_mut(page_one_id).unwrap().set(
        "Annots",
        vec![Object::Reference(target_id), Object::Reference(popup_id), Object::Reference(label_id)],
    );

    let input_path = temp_pdf_path("append-note-geometry-input");
    let output_path = temp_pdf_path("append-note-geometry-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&input_path, &original_bytes).unwrap();
    write(&output_path, &original_bytes).unwrap();

    let modified_at = "D:20260609123456Z";
    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            geometry_updates: vec![NoteGeometryUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                page_index: 1,
                marker_rect: MarkerRect {
                    left: 0.6,
                    top: 0.25,
                    width: 0.15,
                    height: 0.12,
                },
                color: Some(Some("#336699".to_string())),
                open: Some(true),
            }, NoteGeometryUpdate {
                object_number: label_id.0,
                generation_number: label_id.1,
                page_index: 0,
                marker_rect: MarkerRect { left: 0.25, top: 0.6, width: 0.5, height: 0.3 },
                color: Some(Some("#f59e0b".to_string())),
                open: None,
            }],
            ..NativeMutationsFile::default()
        },
        modified_at,
    )
    .unwrap();

    let loaded = Document::load(&output_path).unwrap();
    let label = loaded.get_dictionary(label_id).unwrap();
    assert_eq!(label.get(b"C").unwrap(), document.get_dictionary(label_id).unwrap().get(b"C").unwrap());
    let page_one_annots = get_page_annots(&loaded, page_one_id).unwrap();
    let page_two_annots = get_page_annots(&loaded, page_two_id).unwrap();
    assert!(!page_one_annots.iter().any(|object| {
        object.as_reference().ok() == Some(target_id)
            || object.as_reference().ok() == Some(popup_id)
    }));
    assert!(page_two_annots
        .iter()
        .any(|object| object.as_reference().ok() == Some(target_id)));
    assert!(page_two_annots
        .iter()
        .any(|object| object.as_reference().ok() == Some(popup_id)));

    let expected_rect = PdfRect {
        x1: 125.0,
        y1: 59.0,
        x2: 145.0,
        y2: 79.0,
    };
    let target = loaded.get_dictionary(target_id).unwrap();
    assert_eq!(
        pdf_string_to_text(target.get(b"M").unwrap()),
        Some(modified_at.to_string())
    );
    let color = target.get(b"C").unwrap().as_array().unwrap();
    assert_approximately(color[0].as_float().unwrap() as f64, 0.2);
    assert_approximately(color[1].as_float().unwrap() as f64, 0.4);
    assert_approximately(color[2].as_float().unwrap() as f64, 0.6);
    assert!(target.get(b"Open").unwrap().as_bool().unwrap());
    assert_eq!(
        target.get(b"P").unwrap().as_reference().unwrap(),
        page_two_id
    );
    assert_approximately(
        parse_rect(target.get(b"Rect").unwrap()).unwrap().x1,
        expected_rect.x1,
    );
    assert_approximately(
        parse_rect(target.get(b"Rect").unwrap()).unwrap().y1,
        expected_rect.y1,
    );
    let popup = loaded.get_dictionary(popup_id).unwrap();
    assert_eq!(
        pdf_string_to_text(popup.get(b"M").unwrap()),
        Some(modified_at.to_string())
    );
    assert_eq!(
        popup.get(b"P").unwrap().as_reference().unwrap(),
        page_two_id
    );
    let popup_rect = parse_rect(popup.get(b"Rect").unwrap()).unwrap();
    assert_approximately(popup_rect.x1, expected_rect.x1);
    assert_approximately(popup_rect.y1, expected_rect.y1);
    assert_approximately(popup_rect.x2, expected_rect.x2);
    assert_approximately(popup_rect.y2, expected_rect.y2);

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn reports_missing_note_text_update_targets() {
    let mut document = Document::with_version("1.7");
    let updates = vec![NoteTextUpdate {
        object_number: 404,
        generation_number: 0,
        text: "missing".to_string(),
        text_changed: None,
    }];

    assert!(update_note_text(&mut document, &updates, "D:20260609123456Z").is_err());
}

#[test]
fn appends_note_text_update_as_incremental_revision() {
    let (mut document, target_id, popup_id) = create_test_note_pdf();
    let input_path = temp_pdf_path("append-input");
    let output_path = temp_pdf_path("append-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&input_path, &original_bytes).unwrap();
    write(&output_path, &original_bytes).unwrap();

    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                text: "incremental hello".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260609123456+03'00'",
    )
    .unwrap();

    let output_bytes = read(&output_path).unwrap();
    assert!(output_bytes.starts_with(&original_bytes));
    assert!(output_bytes.len() > original_bytes.len());
    assert!(output_bytes
        .windows(b"/Prev".len())
        .any(|window| window == b"/Prev"));

    let loaded = Document::load(&output_path).unwrap();
    assert_eq!(
        string_bytes(&loaded, target_id, b"Contents"),
        encode_pdf_text_string("incremental hello")
    );
    assert_eq!(
        string_bytes(&loaded, popup_id, b"Contents"),
        encode_pdf_text_string("incremental hello")
    );

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn validates_incremental_append_tail_without_full_document_load() {
    let (mut document, target_id, popup_id) = create_test_note_pdf();
    let input_path = temp_pdf_path("append-tail-valid-input");
    let output_path = temp_pdf_path("append-tail-valid-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&input_path, &original_bytes).unwrap();
    write(&output_path, &original_bytes).unwrap();
    let previous_document = Document::load(&input_path).unwrap();

    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                text: "tail validation".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260609123456+03'00'",
    )
    .unwrap();

    validate_incremental_append_output(
        &output_path,
        u64::try_from(original_bytes.len()).unwrap(),
        previous_document.xref_start as u64,
        &[target_id, popup_id],
    )
    .unwrap();

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn rejects_incremental_append_tail_with_corrupt_object_header() {
    let (mut document, target_id, popup_id) = create_test_note_pdf();
    document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    let input_path = temp_pdf_path("append-tail-corrupt-input");
    let output_path = temp_pdf_path("append-tail-corrupt-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&input_path, &original_bytes).unwrap();
    write(&output_path, &original_bytes).unwrap();
    let previous_document = Document::load(&input_path).unwrap();

    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                text: "tail corruption".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260609123456+03'00'",
    )
    .unwrap();

    let mut output_bytes = read(&output_path).unwrap();
    let object_header = format!("{} {} obj", target_id.0, target_id.1);
    let appended_offset = output_bytes[original_bytes.len()..]
        .windows(object_header.len())
        .position(|window| window == object_header.as_bytes())
        .unwrap()
        + original_bytes.len();
    let corrupt_header = vec![b'x'; object_header.len()];
    output_bytes[appended_offset..appended_offset + object_header.len()]
        .copy_from_slice(&corrupt_header);
    write(&output_path, &output_bytes).unwrap();

    let error = validate_incremental_append_output(
        &output_path,
        u64::try_from(original_bytes.len()).unwrap(),
        previous_document.xref_start as u64,
        &[target_id, popup_id],
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("does not point to its object header"));

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn append_note_text_update_requires_output_copy() {
    let (mut document, target_id, _) = create_test_note_pdf();
    let input_path = temp_pdf_path("append-copy-input");
    let output_path = temp_pdf_path("append-copy-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    let wrong_same_size_bytes = vec![b'x'; original_bytes.len()];
    write(&input_path, &original_bytes).unwrap();
    write(&output_path, &wrong_same_size_bytes).unwrap();

    let error = append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                text: "incremental hello".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260609123456+03'00'",
    )
    .unwrap_err()
    .to_string();

    assert!(error.contains("byte-for-byte copy"));

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn rolls_back_target_bytes_when_incremental_append_fails_mid_write() {
    struct FaultInjectingTarget {
        bytes: Vec<u8>,
        remaining_before_failure: usize,
        rollback_count: usize,
        sync_count: usize,
    }

    impl Write for FaultInjectingTarget {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.remaining_before_failure == 0 {
                return Err(std::io::Error::other("injected append failure"));
            }
            let written = bytes.len().min(self.remaining_before_failure);
            self.bytes.extend_from_slice(&bytes[..written]);
            self.remaining_before_failure -= written;
            Ok(written)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl AppendRollback for FaultInjectingTarget {
        fn rollback_to(&mut self, len: u64) -> std::io::Result<()> {
            self.bytes.truncate(usize::try_from(len).unwrap());
            self.rollback_count += 1;
            Ok(())
        }

        fn sync_all(&mut self) -> std::io::Result<()> {
            self.sync_count += 1;
            Ok(())
        }
    }

    let original = b"%PDF-1.7\noriginal revision\n%%EOF\n";
    let mut target = FaultInjectingTarget {
        bytes: original.to_vec(),
        remaining_before_failure: 7,
        rollback_count: 0,
        sync_count: 0,
    };

    let error = write_incremental_revision_transactionally(
        &mut target,
        u64::try_from(original.len()).unwrap(),
        |writer| {
            writer.write_all(b"partial incremental revision that must be rolled back")?;
            Ok(())
        },
    )
    .unwrap_err();

    assert!(error.to_string().contains("injected append failure"));
    assert_eq!(target.bytes, original);
    assert_eq!(target.rollback_count, 1);
    assert_eq!(target.sync_count, 1);
}

#[test]
fn append_seed_check_detects_same_file_aliases() {
    let input_path = temp_pdf_path("append-same-file-detect");
    write(&input_path, b"%PDF-1.7\n").unwrap();
    let alias_path = input_path
        .parent()
        .unwrap()
        .join(".")
        .join(input_path.file_name().unwrap());
    let other_path = temp_pdf_path("append-other-file-detect");
    write(&other_path, b"%PDF-1.7\n").unwrap();

    assert!(append_paths_refer_to_same_file(&input_path, &input_path));
    assert!(append_paths_refer_to_same_file(&input_path, &alias_path));
    assert!(!append_paths_refer_to_same_file(&input_path, &other_path));

    let _ = remove_file(input_path);
    let _ = remove_file(other_path);
}

#[test]
fn appends_note_text_update_when_input_and_output_are_same_file() {
    let (mut document, target_id, popup_id) = create_test_note_pdf();
    let pdf_path = temp_pdf_path("append-in-place");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();

    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                text: "same path update".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260609123456+03'00'",
    )
    .unwrap();

    let output_bytes = read(&pdf_path).unwrap();
    assert!(output_bytes.starts_with(&original_bytes));
    assert!(output_bytes.len() > original_bytes.len());

    let loaded = Document::load(&pdf_path).unwrap();
    assert_eq!(
        string_bytes(&loaded, target_id, b"Contents"),
        encode_pdf_text_string("same path update")
    );
    assert_eq!(
        string_bytes(&loaded, popup_id, b"Contents"),
        encode_pdf_text_string("same path update")
    );

    let _ = remove_file(pdf_path);
}

#[test]
fn appends_private_staged_mutations_in_place_and_rolls_back_failed_revisions() {
    let (mut document, target_id, _) = create_test_note_pdf();
    let pdf_path = temp_pdf_path("append-private-stage-in-place");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();

    append_native_mutations_in_place(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                text: "private staged update".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260609123456+03'00'",
        None,
    )
    .unwrap();

    let after_success = read(&pdf_path).unwrap();
    assert!(after_success.starts_with(&original_bytes));
    assert!(after_success.len() > original_bytes.len());

    let failed_revision = append_native_mutations_in_place(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: 404,
                generation_number: 0,
                text: "must roll back".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260609123456+03'00'",
        None,
    );
    assert!(failed_revision.is_err());
    assert_eq!(read(&pdf_path).unwrap(), after_success);

    let prefix = format!(
        ".{}.evb-tmp-",
        pdf_path.file_name().unwrap().to_string_lossy()
    );
    assert!(!fs::read_dir(pdf_path.parent().unwrap())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .any(|entry| entry.file_name().to_string_lossy().starts_with(&prefix)));
    let _ = remove_file(pdf_path);
}

#[cfg(windows)]
#[test]
fn windows_in_place_append_succeeds_when_delete_sharing_is_denied() {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;

    let (mut document, target_id, _) = create_test_note_pdf();
    let pdf_path = temp_pdf_path("append-no-delete-share");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();
    let held_reader = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&pdf_path)
        .unwrap();
    let mutations = NativeMutationsFile {
        updates: vec![NoteTextUpdate {
            object_number: target_id.0,
            generation_number: target_id.1,
            text: "update without delete sharing".to_string(),
            text_changed: None,
        }],
        ..NativeMutationsFile::default()
    };

    let staged_error = append_native_mutations_path(
        &pdf_path,
        &pdf_path,
        &mutations,
        "D:20260609123456Z",
        None,
    )
    .expect_err("staged publication must require delete sharing");
    assert!(
        staged_error.to_string().contains("os error 5"),
        "unexpected staged publication error: {staged_error}",
    );
    assert_eq!(read(&pdf_path).unwrap(), original_bytes);

    append_native_mutations_in_place(
        &pdf_path,
        &pdf_path,
        &mutations,
        "D:20260609123456Z",
        None,
    )
    .unwrap();

    let updated_bytes = read(&pdf_path).unwrap();
    assert!(updated_bytes.starts_with(&original_bytes));
    let updated = Document::load(&pdf_path).unwrap();
    assert_eq!(
        string_bytes(&updated, target_id, b"Contents"),
        encode_pdf_text_string("update without delete sharing"),
    );

    drop(held_reader);
    let _ = remove_file(pdf_path);
}

#[test]
fn rejects_private_staged_append_to_a_distinct_output_path() {
    let (mut document, target_id, _) = create_test_note_pdf();
    let input_path = temp_pdf_path("append-private-stage-input");
    let output_path = temp_pdf_path("append-private-stage-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&input_path, &original_bytes).unwrap();
    write(&output_path, &original_bytes).unwrap();

    let error = append_native_mutations_in_place(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                text: "must be rejected".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260609123456Z",
        None,
    )
    .unwrap_err();

    assert!(error.to_string().contains("identical input and output paths"));
    assert_eq!(read(&input_path).unwrap(), original_bytes);
    assert_eq!(read(&output_path).unwrap(), original_bytes);
    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn appends_annotation_delete_as_incremental_revision() {
    let (mut document, page_id) = create_test_document();
    let popup_id = document.add_object(dictionary! {
        "Subtype" => "Popup",
        "Contents" => Object::string_literal("popup"),
    });
    let target_id = document.add_object(dictionary! {
        "Subtype" => "Text",
        "Contents" => Object::string_literal("note"),
        "Popup" => popup_id,
    });
    let unrelated_id = document.add_object(dictionary! {
        "Subtype" => "Highlight",
        "Contents" => Object::string_literal("keep"),
    });
    document.get_dictionary_mut(page_id).unwrap().set(
        "Annots",
        vec![
            Object::Reference(target_id),
            Object::Reference(popup_id),
            Object::Reference(unrelated_id),
        ],
    );
    let input_path = temp_pdf_path("append-delete-input");
    let output_path = temp_pdf_path("append-delete-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&input_path, &original_bytes).unwrap();
    write(&output_path, &original_bytes).unwrap();

    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            updates: Vec::new(),
            free_text_notes: Vec::new(),
            deletes: vec![AnnotationDelete {
                page_index: 0,
                object_number: Some(target_id.0),
                generation_number: Some(target_id.1),
                stable_key: None,
                created_at: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260609123456+03'00'",
    )
    .unwrap();

    let output_bytes = read(&output_path).unwrap();
    assert!(output_bytes.starts_with(&original_bytes));
    assert!(output_bytes.len() > original_bytes.len());

    let loaded = Document::load(&output_path).unwrap();
    let annots = get_page_annots(&loaded, page_id).unwrap();
    let refs: Vec<ObjectId> = annots
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .collect();
    assert!(!refs.contains(&target_id));
    assert!(!refs.contains(&popup_id));
    assert!(refs.contains(&unrelated_id));

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn deletes_popup_free_text_by_stable_key_when_page_geometry_is_unavailable() {
    let (mut document, page_id) = create_test_document();
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("MediaBox", vec![0.into(), 0.into(), 1.into()]);
    assert!(resolve_page_view(&document, page_id).is_err());

    let text_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => vec![10.into(), 60.into(), 30.into(), 80.into()],
        "NM" => Object::string_literal("text-note"),
        "P" => page_id,
    });
    let popup_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
        "Rect" => vec![10.into(), 60.into(), 30.into(), 80.into()],
        "P" => page_id,
    });
    let free_text_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![10.into(), 60.into(), 11.into(), 61.into()],
        "NM" => Object::string_literal("evb-note:missing-geometry"),
        "Popup" => popup_id,
        "P" => page_id,
    });
    document
        .get_dictionary_mut(popup_id)
        .unwrap()
        .set("Parent", Object::Reference(free_text_id));
    document.get_dictionary_mut(page_id).unwrap().set(
        "Annots",
        vec![
            Object::Reference(text_id),
            Object::Reference(free_text_id),
            Object::Reference(popup_id),
        ],
    );

    let temp_paths = RemovePdfFilesOnDrop([
        temp_pdf_path("delete-free-text-missing-geometry-input"),
        temp_pdf_path("delete-free-text-missing-geometry-output"),
    ]);
    let input_path = &temp_paths.0[0];
    let output_path = &temp_paths.0[1];
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(input_path, &original_bytes).unwrap();
    write(output_path, &original_bytes).unwrap();

    append_native_mutations(
        input_path,
        output_path,
        &NativeMutationsFile {
            deletes: vec![AnnotationDelete {
                page_index: 0,
                object_number: None,
                generation_number: None,
                stable_key: Some("missing-geometry".to_string()),
                created_at: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260831130000Z",
    )
    .unwrap();

    let loaded = Document::load(output_path).unwrap();
    let refs: Vec<ObjectId> = get_page_annots(&loaded, page_id)
        .unwrap()
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .collect();
    assert!(refs.contains(&text_id));
    assert!(!refs.contains(&free_text_id));
    assert!(!refs.contains(&popup_id));
}

#[test]
fn deletes_a_note_popup_and_transitive_reply_chain() {
    fn fixture() -> (Document, (ObjectId, ObjectId, ObjectId), [ObjectId; 4], ObjectId) {
        let (mut document, page_id) = create_test_document();
        let popup_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Popup",
            "Contents" => Object::string_literal("popup"),
            "P" => Object::Reference(page_id),
        });
        let note_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "NM" => Object::string_literal("note-with-replies"),
            "Contents" => Object::string_literal("note"),
            "Popup" => Object::Reference(popup_id),
            "P" => Object::Reference(page_id),
        });
        document
            .get_dictionary_mut(popup_id)
            .unwrap()
            .set("Parent", Object::Reference(note_id));
        let reply_one_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "IRT" => Object::Reference(note_id),
            "Contents" => Object::string_literal("reply one"),
            "P" => Object::Reference(page_id),
        });
        let reply_two_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "IRT" => Object::Reference(reply_one_id),
            "Contents" => Object::string_literal("reply two"),
            "P" => Object::Reference(page_id),
        });
        let unrelated_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Highlight",
            "Contents" => Object::string_literal("keep"),
            "P" => Object::Reference(page_id),
        });
        document.get_dictionary_mut(page_id).unwrap().set(
            "Annots",
            vec![
                Object::Reference(note_id),
                Object::Reference(popup_id),
                Object::Reference(reply_one_id),
                Object::Reference(reply_two_id),
                Object::Reference(unrelated_id),
            ],
        );
        // A second page lists the nested reply again, and document metadata
        // names the note in /IRT without being an annotation any page lists.
        let pages = document.get_dictionary(page_id).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
        let other_page = document.add_object(dictionary! {"Type" => "Page", "Parent" => pages, "Annots" => vec![Object::Reference(reply_two_id)]});
        let tree = document.get_dictionary_mut(pages).unwrap();
        tree.set("Kids", vec![Object::Reference(page_id), Object::Reference(other_page)]);
        tree.set("Count", 2);
        let info = document.add_object(dictionary! {"Title" => Object::string_literal("kept"), "IRT" => note_id});
        document.trailer.set("Info", info);
        (
            document,
            (page_id, other_page, info),
            [note_id, popup_id, reply_one_id, reply_two_id],
            unrelated_id,
        )
    }

    let (mut document, (page_id, other_page, info), deleted_ids, unrelated_id) = fixture();
    delete_annotations(
        &mut document,
        &[AnnotationDelete {
            page_index: 0,
            object_number: Some(deleted_ids[0].0),
            generation_number: Some(deleted_ids[0].1),
            stable_key: None,
            created_at: None,
        }],
    )
    .unwrap();
    assert_eq!(
        get_page_annots(&document, page_id).unwrap(),
        vec![Object::Reference(unrelated_id)]
    );
    for object_id in deleted_ids {
        assert!(!document.objects.contains_key(&object_id));
    }
    assert_eq!(get_page_annots(&document, other_page).unwrap(), Vec::<Object>::new());
    assert!(document.get_dictionary(info).unwrap().has(b"Title"), "metadata is no annotation");

    let (document, (page_id, other_page, info), deleted_ids, unrelated_id) = fixture();
    let mut incremental = IncrementalDocument::from_document(document, 0, None);
    delete_annotations(
        &mut incremental,
        &[AnnotationDelete {
            page_index: 0,
            object_number: Some(deleted_ids[0].0),
            generation_number: Some(deleted_ids[0].1),
            stable_key: None,
            created_at: None,
        }],
    )
    .unwrap();
    let revision = &incremental;
    assert_eq!(
        get_page_annots(revision, page_id).unwrap(),
        vec![Object::Reference(unrelated_id)]
    );
    for object_id in deleted_ids {
        assert!(matches!(revision.object(object_id), Ok(Object::Null)));
    }
    assert_eq!(get_page_annots(revision, other_page).unwrap(), Vec::<Object>::new());
    assert!(revision.dictionary(info).unwrap().has(b"Title"), "metadata is no annotation");
}

/// Reviewers' programs hide the replies that hold a review status, so a reply's
/// flags must not hold its note in the document.
#[test]
fn deletes_a_note_whose_reply_is_hidden_but_not_a_locked_note() {
    fn fixture(note_flags: i64) -> (Document, ObjectId, ObjectId, ObjectId) {
        let (mut document, page_id) = create_test_document();
        let note_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "F" => note_flags,
            "Contents" => Object::string_literal("note"),
            "P" => Object::Reference(page_id),
        });
        let status_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "F" => 30,
            "IRT" => Object::Reference(note_id),
            "State" => Object::string_literal("Accepted"),
            "StateModel" => Object::string_literal("Review"),
            "P" => Object::Reference(page_id),
        });
        document.get_dictionary_mut(page_id).unwrap().set(
            "Annots",
            vec![Object::Reference(note_id), Object::Reference(status_id)],
        );
        (document, page_id, note_id, status_id)
    }
    fn delete(document: &mut impl PdfObjectStore, note_id: ObjectId) -> Result<()> {
        delete_annotations(
            document,
            &[AnnotationDelete {
                page_index: 0,
                object_number: Some(note_id.0),
                generation_number: Some(note_id.1),
                stable_key: None,
                created_at: None,
            }],
        )
    }

    let (mut document, page_id, note_id, status_id) = fixture(28);
    delete(&mut document, note_id).unwrap();
    assert_eq!(get_page_annots(&document, page_id).unwrap(), Vec::<Object>::new());
    assert!(!document.objects.contains_key(&note_id));
    assert!(!document.objects.contains_key(&status_id));

    let (document, page_id, note_id, status_id) = fixture(28);
    let mut incremental = IncrementalDocument::from_document(document, 0, None);
    delete(&mut incremental, note_id).unwrap();
    assert_eq!(get_page_annots(&incremental, page_id).unwrap(), Vec::<Object>::new());
    for object_id in [note_id, status_id] {
        assert!(matches!(incremental.object(object_id), Ok(Object::Null)));
    }

    let (mut document, page_id, note_id, _) = fixture(128);
    let error = delete(&mut document, note_id).unwrap_err().to_string();
    assert!(error.contains("visibility or edit restrictions"), "{error}");
    assert_eq!(get_page_annots(&document, page_id).unwrap().len(), 2);
}

#[test]
fn refuses_deleting_note_or_batch_with_locked_reply() {
    fn fixture(reply_flags: i64, nested: bool) -> (Document, ObjectId, ObjectId, ObjectId) {
        let (mut document, page_id) = create_test_document();
        let other_note_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "F" => 28,
            "Contents" => Object::string_literal("other unlocked note"),
            "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
            "P" => Object::Reference(page_id),
        });
        let parent_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "F" => 28,
            "Contents" => Object::string_literal("parent note"),
            "Rect" => vec![40.into(), 40.into(), 60.into(), 60.into()],
            "P" => Object::Reference(page_id),
        });
        let mut annots = vec![Object::Reference(other_note_id), Object::Reference(parent_id)];
        let reply_parent = if nested {
            let mid_id = document.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "F" => 28,
                "IRT" => Object::Reference(parent_id),
                "Contents" => Object::string_literal("unlocked reply"),
                "P" => Object::Reference(page_id),
            });
            annots.push(Object::Reference(mid_id));
            mid_id
        } else {
            parent_id
        };
        let locked_reply_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "F" => reply_flags,
            "IRT" => Object::Reference(reply_parent),
            "Contents" => Object::string_literal("locked reply"),
            "P" => Object::Reference(page_id),
        });
        annots.push(Object::Reference(locked_reply_id));
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", annots);
        (document, page_id, other_note_id, parent_id)
    }

    // A hidden review-status reply without lock bits does not mark its parent locked.
    let (hidden_doc, _, _, hidden_parent) = fixture(30, false);
    let mut parsed_hidden = Vec::new();
    let hidden_scan = scan_parsed_annotations(&hidden_doc, "D:20261226000000Z", None, |entry| {
        parsed_hidden.push(entry);
        Ok(())
    })
    .unwrap();
    let hidden_note = parsed_hidden
        .iter()
        .find_map(|entry| match entry {
            PdfAnnotationParseEntry::Note(note)
                if matches!(note.location, PdfAnnotationParseLocation::Indirect { object_number, .. } if object_number == u64::from(hidden_parent.0)) =>
            {
                Some(note)
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(hidden_note.replies.len(), 1);
    assert!(hidden_scan.locked_reply_parents.is_empty());

    for (flags, nested) in [(64, false), (128, false), (512, false), (128, true)] {
        let (mut document, page_id, other_note_id, parent_id) = fixture(flags, nested);
        let mut parsed = Vec::new();
        let scan = scan_parsed_annotations(&document, "D:20261226000000Z", None, |entry| {
            parsed.push(entry);
            Ok(())
        })
        .unwrap();
        let parent_note = parsed
            .iter()
            .find_map(|entry| match entry {
                PdfAnnotationParseEntry::Note(note)
                    if matches!(note.location, PdfAnnotationParseLocation::Indirect { object_number, .. } if object_number == u64::from(parent_id.0)) =>
                {
                    Some(note)
                }
                _ => None,
            })
            .unwrap();
        assert!(!parent_note.replies.is_empty());
        assert!(
            scan.locked_reply_parents
                .contains(&format!("{} {} R", parent_id.0, parent_id.1)),
            "flags={flags} nested={nested} must report parent in locked_reply_parents: {:?}",
            scan.locked_reply_parents
        );

        let expected_count = if nested { 4 } else { 3 };
        let batch = vec![
            AnnotationDelete {
                page_index: 0,
                object_number: Some(other_note_id.0),
                generation_number: Some(other_note_id.1),
                stable_key: None,
                created_at: None,
            },
            AnnotationDelete {
                page_index: 0,
                object_number: Some(parent_id.0),
                generation_number: Some(parent_id.1),
                stable_key: None,
                created_at: None,
            },
        ];
        assert!(
            delete_annotations(&mut document, &batch).is_err(),
            "flags={flags} nested={nested} must refuse deleting the whole batch"
        );
        assert_eq!(
            get_page_annots(&document, page_id).unwrap().len(),
            expected_count,
            "no partial deletion allowed for flags={flags} nested={nested}"
        );

        let (document, page_id, other_note_id, parent_id) = fixture(flags, nested);
        let mut incremental = IncrementalDocument::from_document(document, 0, None);
        let batch = vec![
            AnnotationDelete {
                page_index: 0,
                object_number: Some(other_note_id.0),
                generation_number: Some(other_note_id.1),
                stable_key: None,
                created_at: None,
            },
            AnnotationDelete {
                page_index: 0,
                object_number: Some(parent_id.0),
                generation_number: Some(parent_id.1),
                stable_key: None,
                created_at: None,
            },
        ];
        assert!(
            delete_annotations(&mut incremental, &batch).is_err(),
            "incremental writer must refuse flags={flags} nested={nested}"
        );
        assert_eq!(
            get_page_annots(&incremental, page_id).unwrap().len(),
            expected_count,
            "incremental writer must not partially delete for flags={flags} nested={nested}"
        );
    }
}

#[test]
fn damaged_or_unreadable_locked_reply_keeps_parent_readable_without_v1_reply_field() {
    fn build_doc(reply_dict: Dictionary) -> (Document, ObjectId, ObjectId) {
        let (mut document, page_id) = create_test_document();
        let parent_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "F" => 28,
            "Contents" => Object::string_literal("unlocked parent"),
            "Rect" => vec![40.into(), 40.into(), 60.into(), 60.into()],
            "P" => Object::Reference(page_id),
        });
        let mut reply = reply_dict;
        reply.set("Type", "Annot");
        reply.set("Subtype", "Text");
        reply.set("IRT", Object::Reference(parent_id));
        reply.set("P", Object::Reference(page_id));
        let reply_id = document.add_object(reply);
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(parent_id), Object::Reference(reply_id)]);
        (document, page_id, parent_id)
    }

    // Schema version 1 JSONL replies must not emit a new `readOnly` field that strict v1 readers reject.
    let (locked_doc, _, locked_parent) = build_doc(dictionary! {
        "F" => 128,
        "Contents" => Object::string_literal("locked reply"),
    });
    let jsonl = serialize_annotation_parse(&locked_doc, "D:20261226000000Z", 1 << 20).unwrap();
    let text = String::from_utf8(jsonl).unwrap();
    for line in text.lines().skip(1) {
        let chunk: serde_json::Value = serde_json::from_str(line).unwrap();
        for entry in chunk["entries"].as_array().unwrap() {
            if let Some(replies) = entry.get("replies").and_then(|v| v.as_array()) {
                for reply in replies {
                    assert!(
                        reply.get("readOnly").is_none(),
                        "schemaVersion 1 reply must not contain readOnly: {reply}"
                    );
                }
            }
        }
    }
    let mut locked_doc_delete = locked_doc;
    assert!(delete_annotations(
        &mut locked_doc_delete,
        &[AnnotationDelete {
            page_index: 0,
            object_number: Some(locked_parent.0),
            generation_number: Some(locked_parent.1),
            stable_key: None,
            created_at: None,
        }]
    )
    .is_err());

    // Unreadable locked reply, non-integer /F, and negative /F must NOT hide the unlocked
    // parent note as Foreign, while still refusing deletion of the parent.
    let cases = [
        (
            "locked-unreadable-contents",
            dictionary! {
                "F" => 128,
                "Contents" => Object::Integer(42),
            },
        ),
        (
            "damaged-real-flags",
            dictionary! {
                "F" => Object::Real(4.0),
                "Contents" => Object::string_literal("reply with float /F"),
            },
        ),
        (
            "negative-flags",
            dictionary! {
                "F" => Object::Integer(-1),
                "Contents" => Object::string_literal("reply with negative /F"),
            },
        ),
    ];
    for (label, reply_dict) in cases {
        let (mut doc, page_id, parent_id) = build_doc(reply_dict);
        let mut entries = Vec::new();
        let scan = scan_parsed_annotations(&doc, "D:20261226000000Z", None, |entry| {
            entries.push(entry);
            Ok(())
        })
        .unwrap();
        let parent_note = entries.iter().find_map(|entry| match entry {
            PdfAnnotationParseEntry::Note(note)
                if matches!(note.location, PdfAnnotationParseLocation::Indirect { object_number, .. } if object_number == u64::from(parent_id.0)) =>
            {
                Some(note)
            }
            _ => None,
        });
        assert!(
            parent_note.is_some(),
            "{label}: unlocked parent note must remain readable as Note, got {entries:?}"
        );
        assert!(
            !parent_note.unwrap().read_only,
            "{label}: unlocked parent note must remain editable"
        );
        assert!(
            scan.locked_reply_parents
                .contains(&format!("{} {} R", parent_id.0, parent_id.1)),
            "{label}: damaged/unreadable locked reply must record parent in locked_reply_parents: {:?}",
            scan.locked_reply_parents
        );
        assert!(
            entries
                .iter()
                .any(|entry| matches!(entry, PdfAnnotationParseEntry::Foreign(_))),
            "{label}: unreadable/damaged reply should be emitted as Foreign"
        );
        assert!(
            delete_annotations(
                &mut doc,
                &[AnnotationDelete {
                    page_index: 0,
                    object_number: Some(parent_id.0),
                    generation_number: Some(parent_id.1),
                    stable_key: None,
                    created_at: None,
                }]
            )
            .is_err(),
            "{label}: deleting parent with unreadable/damaged locked reply must fail"
        );
        assert_eq!(get_page_annots(&doc, page_id).unwrap().len(), 2, "{label}");
    }
}

#[test]
fn deletes_explicit_annotation_ref_from_its_p_page_when_page_hint_is_stale() {
    let (mut document, _first_page_id, last_page_id) = create_sparse_million_page_document();
    let target_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "P" => Object::Reference(last_page_id),
        "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
    });
    document
        .get_dictionary_mut(last_page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(target_id)]);
    let mut incremental = IncrementalDocument::from_document(document, 0, None);
    let delete = AnnotationDelete {
        page_index: 0,
        object_number: Some(target_id.0),
        generation_number: Some(target_id.1),
        stable_key: None,
        created_at: None,
    };

    assert!(incremental.previous_document.get_object(target_id).is_ok());
    assert_eq!(
        annotation_page_id(&incremental.previous_document, target_id),
        Some(last_page_id)
    );
    assert_eq!(
        get_page_annots(&incremental.previous_document, last_page_id)
            .unwrap()
            .as_slice(),
        [Object::Reference(target_id)]
    );
    reset_page_tree_node_read_count();
    delete_annotations(&mut incremental, std::slice::from_ref(&delete)).unwrap();

    let revision = &incremental;
    assert!(get_page_annots(revision, last_page_id).unwrap().is_empty());
    assert!(page_tree_node_read_count() < 100);
}

#[test]
fn annotation_delete_postconditions_check_the_explicit_p_page() {
    let (mut document, _first_page_id, last_page_id) = create_sparse_million_page_document();
    let target_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "P" => Object::Reference(last_page_id),
        "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
    });
    document
        .get_dictionary_mut(last_page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(target_id)]);
    let delete = AnnotationDelete {
        page_index: 0,
        object_number: Some(target_id.0),
        generation_number: Some(target_id.1),
        stable_key: None,
        created_at: None,
    };
    let source = NoDensePageIds(&document);

    reset_page_tree_node_read_count();
    let error = validate_annotation_delete_document_postconditions(&source, &[delete])
        .expect_err("a referenced annotation must fail delete postconditions");

    assert!(error
        .to_string()
        .contains("Deleted annotation is still referenced"));
    assert!(page_tree_node_read_count() < 100);
}

#[test]
fn appends_free_text_note_delete_by_stable_key_as_incremental_revision() {
    let (mut document, page_id) = create_test_document();
    let pdf_path = temp_pdf_path("append-free-text-delete-stable-key");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();

    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            updates: Vec::new(),
            free_text_notes: vec![FreeTextNote {
                recovery_data: None,
                page_index: 0,
                stable_key: "uid:0:pdfjs_internal_editor_0".to_string(),
                text: "delete me".to_string(),
                text_changed: None,
                marker_rect: MarkerRect {
                    left: 0.1,
                    top: 0.2,
                    width: 0.0016,
                    height: 0.0016,
                },
                author: None,
                color: None,
                created_at: Some(1781009077000),
                open: false,
            }],
            deletes: Vec::new(),
            ..NativeMutationsFile::default()
        },
        "D:20260609123456+03'00'",
    )
    .unwrap();

    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            updates: Vec::new(),
            free_text_notes: Vec::new(),
            deletes: vec![AnnotationDelete {
                page_index: 0,
                object_number: None,
                generation_number: None,
                stable_key: Some("uid:0:pdfjs_internal_editor_0".to_string()),
                created_at: Some(1781009077000),
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260609123500+03'00'",
    )
    .unwrap();

    let loaded = Document::load(&pdf_path).unwrap();
    let annots = get_page_annots(&loaded, page_id).unwrap();
    let refs: Vec<ObjectId> = annots
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .collect();
    assert!(refs.iter().all(|object_id| {
        !annotation_matches_stable_delete_name(
            &loaded,
            *object_id,
            &AnnotationDelete {
                page_index: 0,
                object_number: None,
                generation_number: None,
                stable_key: Some("uid:0:pdfjs_internal_editor_0".to_string()),
                created_at: Some(1781009077000),
            },
        )
        .unwrap()
    }));

    let _ = remove_file(pdf_path);
}

#[test]
fn appends_free_text_note_as_text_annotation_for_legacy_callers() {
    let (mut document, page_id) = create_test_document();
    let input_path = temp_pdf_path("append-free-text-input");
    let output_path = temp_pdf_path("append-free-text-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&input_path, &original_bytes).unwrap();
    write(&output_path, &original_bytes).unwrap();

    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            updates: Vec::new(),
            free_text_notes: vec![FreeTextNote {
                recovery_data: None,
                page_index: 0,
                stable_key: "uid:0:pdfjs_internal_editor_0".to_string(),
                text: "native editor note".to_string(),
                text_changed: None,
                marker_rect: MarkerRect {
                    left: 0.1,
                    top: 0.2,
                    width: 0.0016,
                    height: 0.0016,
                },
                author: Some("Tester".to_string()),
                color: Some("rgba(255, 204, 0, 0.8)".to_string()),
                created_at: Some(1781009077000),
                open: false,
            }],
            deletes: Vec::new(),
            ..NativeMutationsFile::default()
        },
        "D:20260609123456+03'00'",
    )
    .unwrap();

    let output_bytes = read(&output_path).unwrap();
    assert!(output_bytes.starts_with(&original_bytes));
    assert!(output_bytes
        .windows(b"/Prev".len())
        .any(|window| window == b"/Prev"));

    let loaded = Document::load(&output_path).unwrap();
    let annots = get_page_annots(&loaded, page_id).unwrap();
    let text_ref = annots
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .find(|object_id| {
            loaded
                .get_dictionary(*object_id)
                .map(|dict| annotation_subtype(dict) == "text")
                .unwrap_or(false)
        })
        .unwrap();
    assert!(!annots.iter().filter_map(|object| object.as_reference().ok()).any(|object_id| {
        loaded
            .get_dictionary(object_id)
            .map(|dict| annotation_subtype(dict) == "freetext")
            .unwrap_or(false)
    }));
    let popup_ref = annots
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .find(|object_id| {
            loaded
                .get_dictionary(*object_id)
                .map(|dict| annotation_subtype(dict) == "popup")
                .unwrap_or(false)
        })
        .unwrap();
    let text_note = loaded.get_dictionary(text_ref).unwrap();
    let popup = loaded.get_dictionary(popup_ref).unwrap();
    let rect = parse_rect(text_note.get(b"Rect").unwrap()).unwrap();

    assert_eq!(
        string_bytes(&loaded, text_ref, b"Contents"),
        encode_pdf_text_string("native editor note")
    );
    assert_eq!(
        string_bytes(&loaded, popup_ref, b"Contents"),
        encode_pdf_text_string("native editor note")
    );
    assert_eq!(
        pdf_string_to_text(text_note.get(b"NM").unwrap()).unwrap(),
        "uid:0:pdfjs_internal_editor_0"
    );
    assert_eq!(text_note.get(b"Name").unwrap().as_name().unwrap(), b"Note");
    assert_eq!(
        pdf_string_to_text(text_note.get(b"CreationDate").unwrap()).unwrap(),
        "D:20260609124437Z"
    );
    assert_eq!(annotation_related_ref(text_note, b"Popup"), Some(popup_ref));
    assert_eq!(
        annotation_related_ref(popup, b"Parent"),
        Some(text_ref)
    );
    assert!(text_note.get(b"AP").is_err());
    assert_approximately(rect.width(), 20.0);
    assert_approximately(rect.height(), 20.0);
    assert_approximately((rect.x1 + rect.x2) / 2.0, 20.16);
    assert_approximately((rect.y1 + rect.y2) / 2.0, 79.92);

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn canonical_notes_input_also_writes_a_text_annotation() {
    let (mut document, page_id) = create_test_document();
    let input_path = temp_pdf_path("append-canonical-text-note-input");
    let output_path = temp_pdf_path("append-canonical-text-note-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&input_path, &original_bytes).unwrap();
    write(&output_path, &original_bytes).unwrap();

    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            notes: vec![TextNote {
                recovery_data: None,
                page_index: 0,
                stable_key: "canonical-note".to_string(),
                text: "canonical text".to_string(),
                text_changed: None,
                marker_rect: MarkerRect {
                    left: 0.3,
                    top: 0.4,
                    width: 0.001,
                    height: 0.001,
                },
                author: Some("Canonical author".to_string()),
                color: Some("#336699".to_string()),
                created_at: None,
                open: true,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260831120000Z",
    )
    .unwrap();

    let loaded = Document::load(&output_path).unwrap();
    let note_refs = get_page_annots(&loaded, page_id)
        .unwrap()
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .filter(|object_id| {
            loaded
                .get_dictionary(*object_id)
                .map(|dict| annotation_subtype(dict) == "text")
                .unwrap_or(false)
        })
        .collect::<Vec<_>>();
    assert_eq!(note_refs.len(), 1);
    let note = loaded.get_dictionary(note_refs[0]).unwrap();
    assert_eq!(
        pdf_string_to_text(note.get(b"Contents").unwrap()).as_deref(),
        Some("canonical text")
    );
    assert_eq!(
        pdf_string_to_text(note.get(b"NM").unwrap()).as_deref(),
        Some("canonical-note")
    );
    assert_eq!(
        pdf_string_to_text(note.get(b"T").unwrap()).as_deref(),
        Some("Canonical author")
    );
    assert_eq!(note.get(b"Name").unwrap().as_name().unwrap(), b"Note");
    assert!(note.get(b"Open").unwrap().as_bool().unwrap());
    let rect = parse_rect(note.get(b"Rect").unwrap()).unwrap();
    assert_approximately(rect.width(), 20.0);
    assert_approximately(rect.height(), 20.0);

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn first_edit_converts_only_the_target_marker_and_preserves_its_payload() {
    let (mut document, page_id) = create_test_document();
    let blank_appearance = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 0.into(), 0.into()],
        },
        Vec::new(),
    ));
    let target_popup_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
        "Parent" => (0, 0),
        "Rect" => vec![20.into(), 60.into(), 21.into(), 61.into()],
        "Contents" => Object::string_literal("legacy note"),
    });
    let target_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![20.into(), 60.into(), 21.into(), 61.into()],
        "NM" => Object::string_literal("legacy-target"),
        "Contents" => Object::string_literal("legacy note"),
        "DA" => Object::string_literal("/Helv 12 Tf 0 0 0 rg"),
        "AP" => dictionary! {"N" => blank_appearance},
        "Popup" => target_popup_id,
        "IRT" => (900, 0),
        "UnknownKey" => Object::string_literal("keep me"),
        "P" => page_id,
    });
    document
        .get_dictionary_mut(target_popup_id)
        .unwrap()
        .set("Parent", Object::Reference(target_id));

    let untouched_popup_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
        "Rect" => vec![40.into(), 60.into(), 41.into(), 61.into()],
        "Contents" => Object::string_literal("untouched note"),
    });
    let untouched_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![40.into(), 60.into(), 41.into(), 61.into()],
        "NM" => Object::string_literal("legacy-untouched"),
        "Contents" => Object::string_literal("untouched note"),
        "AP" => dictionary! {"N" => blank_appearance},
        "Popup" => untouched_popup_id,
        "P" => page_id,
    });
    document
        .get_dictionary_mut(untouched_popup_id)
        .unwrap()
        .set("Parent", Object::Reference(untouched_id));
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set(
            "Annots",
            vec![
                Object::Reference(target_id),
                Object::Reference(target_popup_id),
                Object::Reference(untouched_id),
                Object::Reference(untouched_popup_id),
            ],
        );

    let target_before = document.get_dictionary(target_id).unwrap().clone();
    let untouched_before = document.get_object(untouched_id).unwrap().clone();
    let input_path = temp_pdf_path("marker-conversion-input");
    let output_path = temp_pdf_path("marker-conversion-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&input_path, &original_bytes).unwrap();
    write(&output_path, &original_bytes).unwrap();

    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                text: "edited note".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260831123000Z",
    )
    .unwrap();

    let loaded = Document::load(&output_path).unwrap();
    let target = loaded.get_dictionary(target_id).unwrap();
    assert_eq!(annotation_subtype(target), "text");
    assert_unowned_keys_unchanged(
        &target_before,
        target,
        &[
            b"Subtype",
            b"Name",
            b"F",
            b"Rect",
            b"CreationDate",
            b"AP",
            b"DA",
            b"Contents",
            b"M",
        ],
    )
    .unwrap();
    assert!(target.get(b"AP").is_err());
    assert!(target.get(b"DA").is_err());
    assert_eq!(
        string_bytes(&loaded, target_id, b"Contents"),
        encode_pdf_text_string("edited note")
    );
    assert_eq!(
        string_bytes(&loaded, target_popup_id, b"Contents"),
        encode_pdf_text_string("edited note")
    );
    assert_eq!(
        loaded.get_object(untouched_id).unwrap(),
        &untouched_before,
        "a sibling marker must not be rewritten"
    );
    assert_eq!(
        annotation_subtype(loaded.get_dictionary(untouched_id).unwrap()),
        "freetext"
    );

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn editing_a_marker_through_its_popup_converts_the_parent_note() {
    let (mut document, page_id) = create_test_document();
    let blank_appearance = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 0.into(), 0.into()],
        },
        Vec::new(),
    ));
    let popup_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
        "Rect" => vec![20.into(), 60.into(), 21.into(), 61.into()],
        "Contents" => Object::string_literal("legacy note"),
    });
    let marker_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![20.into(), 60.into(), 21.into(), 61.into()],
        "NM" => Object::string_literal("popup-target"),
        "Contents" => Object::string_literal("legacy note"),
        "AP" => dictionary! {"N" => blank_appearance},
        "Popup" => popup_id,
        "P" => page_id,
    });
    document
        .get_dictionary_mut(popup_id)
        .unwrap()
        .set("Parent", Object::Reference(marker_id));
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(marker_id), Object::Reference(popup_id)]);

    let input_path = temp_pdf_path("popup-marker-conversion-input");
    let output_path = temp_pdf_path("popup-marker-conversion-output");
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    write(&input_path, &bytes).unwrap();
    write(&output_path, &bytes).unwrap();
    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: popup_id.0,
                generation_number: popup_id.1,
                text: "popup edit".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260831123100Z",
    )
    .unwrap();

    let loaded = Document::load(&output_path).unwrap();
    assert_eq!(
        annotation_subtype(loaded.get_dictionary(marker_id).unwrap()),
        "text"
    );
    assert_eq!(
        string_bytes(&loaded, marker_id, b"Contents"),
        encode_pdf_text_string("popup edit")
    );
    assert_eq!(
        string_bytes(&loaded, popup_id, b"Contents"),
        encode_pdf_text_string("popup edit")
    );

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn geometry_edit_uses_the_save_timestamp_when_converting_a_marker() {
    let (mut document, page_id) = create_test_document();
    let blank_appearance = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 0.into(), 0.into()],
        },
        Vec::new(),
    ));
    let popup_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
        "Rect" => vec![20.into(), 60.into(), 21.into(), 61.into()],
        "Parent" => (0, 0),
    });
    let marker_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![20.into(), 60.into(), 21.into(), 61.into()],
        "NM" => Object::string_literal("geometry-target"),
        "DA" => Object::string_literal("/F1 12 Tf"),
        "AP" => dictionary! {"N" => blank_appearance},
        "Popup" => popup_id,
        "P" => page_id,
    });
    document
        .get_dictionary_mut(popup_id)
        .unwrap()
        .set("Parent", Object::Reference(marker_id));
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(marker_id), Object::Reference(popup_id)]);

    let modified_at = "D:20260831124000Z";
    update_note_geometry(
        &mut document,
        &[NoteGeometryUpdate {
            object_number: marker_id.0,
            generation_number: marker_id.1,
            page_index: 0,
            marker_rect: MarkerRect {
                left: 0.1,
                top: 0.2,
                width: 0.001,
                height: 0.001,
            },
            color: None,
            open: None,
        }],
        modified_at,
    )
    .unwrap();

    let marker = document.get_dictionary(marker_id).unwrap();
    assert_eq!(annotation_subtype(marker), "text");
    assert_eq!(
        pdf_string_to_text(marker.get(b"M").unwrap()),
        Some(modified_at.to_string())
    );
    assert_eq!(marker.get(b"Name").unwrap().as_name().unwrap(), b"Note");
    assert!(marker.get(b"AP").is_err());
    assert!(marker.get(b"DA").is_err());
    let rect = parse_rect(marker.get(b"Rect").unwrap()).unwrap();
    assert_approximately(rect.width(), 20.0);
    assert_approximately(rect.height(), 20.0);
    let popup_rect = parse_rect(
        document.get_dictionary(popup_id).unwrap().get(b"Rect").unwrap(),
    )
    .unwrap();
    assert_approximately(popup_rect.width(), 20.0);
    assert_approximately(popup_rect.height(), 20.0);
}

#[test]
fn text_edit_keeps_a_marker_when_the_note_icon_does_not_fit() {
    let build_document = || {
        let (mut document, page_id) = create_test_document();
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("MediaBox", vec![0.into(), 0.into(), 10.into(), 10.into()]);
        let blank_appearance = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 0.into(), 0.into()],
            },
            Vec::new(),
        ));
        let popup_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Popup",
            "Rect" => vec![1.into(), 8.into(), 1.1.into(), 8.1.into()],
        });
        let marker_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![1.into(), 8.into(), 1.1.into(), 8.1.into()],
            "NM" => Object::string_literal("tiny-marker"),
            "Contents" => Object::string_literal("old text"),
            "AP" => dictionary! {"N" => blank_appearance},
            "Popup" => popup_id,
            "P" => page_id,
        });
        document
            .get_dictionary_mut(popup_id)
            .unwrap()
            .set("Parent", Object::Reference(marker_id));
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(marker_id), Object::Reference(popup_id)]);
        (document, marker_id, popup_id)
    };

    let modified_at = "D:20260831124500Z";
    let (mut document, marker_id, popup_id) = build_document();
    assert!(update_annotation_text_by_ref(&mut document, marker_id, "edited", modified_at).unwrap());
    assert_eq!(
        annotation_subtype(document.get_dictionary(marker_id).unwrap()),
        "freetext"
    );
    assert_eq!(
        string_bytes(&document, marker_id, b"Contents"),
        encode_pdf_text_string("edited")
    );
    assert_eq!(
        string_bytes(&document, popup_id, b"Contents"),
        encode_pdf_text_string("edited")
    );

    let (document, marker_id, popup_id) = build_document();
    let mut incremental = IncrementalDocument::from_document(document, 0, None);
    assert!(update_annotation_text_by_ref(
        &mut incremental,
        marker_id,
        "edited",
        modified_at,
    )
    .unwrap());
    let revision = &incremental;
    assert_eq!(annotation_subtype(revision.dictionary(marker_id).unwrap()), "freetext");
    assert_eq!(
        revision
            .dictionary(marker_id)
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_str()
            .unwrap(),
        encode_pdf_text_string("edited").as_slice()
    );
    assert_eq!(
        revision
            .dictionary(popup_id)
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_str()
            .unwrap(),
        encode_pdf_text_string("edited").as_slice()
    );
}

#[test]
fn appends_and_updates_visible_free_text_editor_as_incremental_revision() {
    let (mut document, page_id) = create_test_document();
    let pdf_path = temp_pdf_path("append-visible-free-text-editor");
    let _cleanup = RemovePdfFilesOnDrop([pdf_path.clone()]);
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();

    for (text, modified_at) in [
        ("asdfadf", "D:20260826161128+04'00'"),
        ("saved text", "D:20260826161200+04'00'"),
    ] {
        append_native_mutations(
            &pdf_path,
            &pdf_path,
            &NativeMutationsFile {
                text_boxes: vec![TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
                    page_index: 0,
                    stable_key: "pdfjs_internal_editor_0".to_string(),
                    annotation_id: None,
                    text: text.to_string(),
                    rect: [2.0, 54.0, 198.0, 80.0],
                    rotation: 0,
                    font_size: 16.0,
                    color: [245, 158, 11],
                    author: None,
                    created_at: None,
                    modified_at: None,
                    text_changed: None,
                }],
                ..NativeMutationsFile::default()
            },
            modified_at,
        )
        .unwrap();
    }

    let loaded = Document::load(&pdf_path).unwrap();
    let free_text_refs: Vec<ObjectId> = get_page_annots(&loaded, page_id)
        .unwrap()
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .filter(|object_id| {
            loaded
                .get_dictionary(*object_id)
                .map(|dict| annotation_subtype(dict) == "freetext")
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(free_text_refs.len(), 1);
    let dict = loaded.get_dictionary(free_text_refs[0]).unwrap();
    assert_eq!(
        dict.get(b"Contents").unwrap().as_str().unwrap(),
        encode_pdf_text_string("saved text"),
    );
    assert!(dict.get(b"Popup").is_err());
    assert!(
        String::from_utf8_lossy(dict.get(b"DA").unwrap().as_str().unwrap()).contains("/Helv 16 Tf")
    );
    let appearance_ref = dict
        .get(b"AP")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"N")
        .unwrap()
        .as_reference()
        .unwrap();
    let appearance = loaded
        .get_object(appearance_ref)
        .unwrap()
        .as_stream()
        .unwrap();
    let appearance_text = String::from_utf8_lossy(&appearance.content);
    assert!(appearance_text.contains("0.9608 0.6196 0.0431 rg"));
    let actual_text: String = lopdf::content::Content::decode_strict(&appearance.content).unwrap().operations
        .iter().filter(|operation| operation.operator == "BDC")
        .filter_map(|operation| operation.operands.get(1).and_then(|object| object.as_dict().ok()))
        .filter_map(|properties| properties.get(b"ActualText").ok().and_then(pdf_string_to_text))
        .collect();
    assert_eq!(actual_text, "saved text");

}

#[test]
fn text_box_create_round_trips_canonical_properties_and_metadata() {
    let (mut document, page_id) = create_test_document();
    let pdf_path = temp_pdf_path("append-text-box-create-parse");
    let _cleanup = RemovePdfFilesOnDrop([pdf_path.clone()]);
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();

    let text = "Wrapping text box";
    let created_at = 1_780_000_000_000;
    let modified_at = 1_780_000_060_000;
    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            text_boxes: vec![TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
                page_index: 0,
                stable_key: "text-box-create".to_string(),
                annotation_id: None,
                text: text.to_string(),
                rect: [10.0, 20.0, 110.0, 80.0],
                rotation: 0,
                font_size: 16.0,
                color: [17, 24, 39],
                author: Some("Ada Lovelace".to_string()),
                created_at: Some(created_at),
                modified_at: Some(modified_at),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260831120000Z",
    )
    .unwrap();

    let loaded = Document::load(&pdf_path).unwrap();
    let text_box_id = get_page_annots(&loaded, page_id)
        .unwrap()
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .find(|object_id| {
            loaded
                .get_dictionary(*object_id)
                .ok()
                .and_then(read_annotation_name)
                .as_deref()
                == Some("text-box-create")
        })
        .expect("created text box should be referenced by the page");
    let dict = loaded.get_dictionary(text_box_id).unwrap();
    assert_eq!(pdf_string_to_text(dict.get(b"T").unwrap()).as_deref(), Some("Ada Lovelace"));
    assert_eq!(
        pdf_string_to_text(dict.get(b"CreationDate").unwrap()).as_deref(),
        Some(shape_pdf_date(Some(created_at), "D:19700101000000Z").as_str()),
    );
    assert_eq!(
        pdf_string_to_text(dict.get(b"M").unwrap()).as_deref(),
        Some(shape_pdf_date(Some(modified_at), "D:19700101000000Z").as_str()),
    );

    let parsed = collect_parsed_annotations(&loaded, "D:20260831120000Z").unwrap();
    let parsed_text_box = parsed
        .iter()
        .find_map(|entry| match entry {
            PdfAnnotationParseEntry::TextBox(value) if value.name == "text-box-create" => {
                Some(value)
            }
            _ => None,
        })
        .expect("created text box should parse as a text box");
    assert_eq!(parsed_text_box.text, text);
    assert_eq!(parsed_text_box.author.as_deref(), Some("Ada Lovelace"));
    assert_eq!(parsed_text_box.created_at, Some(created_at as i64));
    assert_eq!(parsed_text_box.modified_at, Some(modified_at as i64));
    assert_eq!(parsed_text_box.rotation, 0);
    assert_eq!(parsed_text_box.font_size, 16.0);
    assert_eq!(parsed_text_box.color, "#111827");
    assert_approximately(parsed_text_box.rect.left, 0.05);
    assert_approximately(parsed_text_box.rect.top, 0.2);
    assert_approximately(parsed_text_box.rect.width, 0.5);
    assert_approximately(parsed_text_box.rect.height, 0.6);

    let appearance_ref = dict
        .get(b"AP")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"N")
        .unwrap()
        .as_reference()
        .unwrap();
    let appearance = loaded
        .get_object(appearance_ref)
        .unwrap()
        .as_stream()
        .unwrap();
    let appearance_text = String::from_utf8_lossy(&appearance.content);
    assert!(appearance_text.matches(" Tj").count() > 1);
    let layout = crate::text_box_font::layout;
    let width = |line: &str| layout(line.trim_end(), f64::MAX, 16.0)[0].width;
    for line in layout(text, 100.0, 16.0) {
        // This mirrors the writer's line-break measurement; rendered fit is checked by the PDF appearance assertions above.
        assert!(width(&line.text) <= 100.0);
    }
    let lines: Vec<_> = layout("aaa    bbb", 35.0, 16.0).into_iter().map(|line| line.text).collect();
    assert_eq!(lines.concat(), "aaa    bbb");
    for line in lines {
        assert!(width(&line) <= 35.0);
    }
}

#[test]
fn combined_note_geometry_and_text_box_save_preserves_entity_modified_at() {
    let (mut document, page_id) = create_test_document();
    let pdf_path = temp_pdf_path("combined-note-geometry-text-box");
    let _cleanup = RemovePdfFilesOnDrop([pdf_path.clone()]);
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, original_bytes).unwrap();

    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            text_boxes: vec![TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
                page_index: 0,
                stable_key: "combined-text-box".to_string(),
                annotation_id: None,
                text: "first save".to_string(),
                rect: [10.0, 20.0, 110.0, 80.0],
                rotation: 0,
                font_size: 16.0,
                color: [17, 24, 39],
                author: None,
                created_at: None,
                modified_at: Some(1_780_000_060_000),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260831120000Z",
    )
    .unwrap();

    let first_save = Document::load(&pdf_path).unwrap();
    let text_box_id = get_page_annots(&first_save, page_id)
        .unwrap()
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .find(|object_id| {
            first_save
                .get_dictionary(*object_id)
                .ok()
                .and_then(read_annotation_name)
                .as_deref()
                == Some("combined-text-box")
        })
        .expect("first save should create the text box");

    let second_modified_at = 1_780_000_120_000;
    let second_operation_modified_at = "D:20260831130000Z";
    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            geometry_updates: vec![NoteGeometryUpdate {
                object_number: text_box_id.0,
                generation_number: text_box_id.1,
                page_index: 0,
                marker_rect: MarkerRect {
                    left: 0.1,
                    top: 0.2,
                    width: 0.5,
                    height: 0.6,
                },
                color: None,
                open: None,
            }],
            text_boxes: vec![TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
                page_index: 0,
                stable_key: "combined-text-box".to_string(),
                annotation_id: Some(format_pdf_object_ref(text_box_id)),
                text: "second save".to_string(),
                rect: [20.0, 20.0, 120.0, 80.0],
                rotation: 0,
                font_size: 16.0,
                color: [17, 24, 39],
                author: None,
                created_at: None,
                modified_at: Some(second_modified_at),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        second_operation_modified_at,
    )
    .unwrap();

    let second_save = Document::load(&pdf_path).unwrap();
    let dict = second_save.get_dictionary(text_box_id).unwrap();
    assert_eq!(
        pdf_string_to_text(dict.get(b"Contents").unwrap()).as_deref(),
        Some("second save")
    );
    assert_eq!(
        pdf_string_to_text(dict.get(b"M").unwrap()).as_deref(),
        Some(shape_pdf_date(Some(second_modified_at), second_operation_modified_at).as_str())
    );
    let rect = parse_rect(dict.get(b"Rect").unwrap()).unwrap();
    assert_approximately(rect.x1, 20.0);
    assert_approximately(rect.y1, 20.0);
    assert_approximately(rect.x2, 120.0);
    assert_approximately(rect.y2, 80.0);
}

#[test]
fn refuses_foreign_freetext_targets_before_rewrite_or_append() {
    let mut accepted = Vec::new();
    for (page_rotation, annotation_rotation, with_da) in
        [(90, 0, true), (270, 0, true), (0, 45, true), (0, 0, false)]
    {
        for by_reference in [true, false] {
            for append in [false, true] {
                for moved in [false, true] {
                    let (mut document, page_id) = create_test_document();
                    let page = document.get_dictionary_mut(page_id).unwrap();
                    page.set("MediaBox", vec![0.into(), 0.into(), 600.into(), 800.into()]);
                    page.set("Rotate", page_rotation);
                    let appearance = document.add_object(Stream::new(
                        dictionary! {"Type" => "XObject", "Subtype" => "Form",
                        "BBox" => vec![0.into(), 0.into(), 300.into(), 40.into()]},
                        b"BT /Helv 12 Tf (Project 8 foreign annotation) Tj ET".to_vec(),
                    ));
                    let mut annotation = dictionary! {
                        "Type" => "Annot", "Subtype" => "FreeText", "P" => page_id,
                        "NM" => Object::string_literal("foreign-text"),
                        "Rect" => vec![100.into(), 400.into(), 400.into(), 440.into()],
                        "Rotate" => annotation_rotation,
                        "Contents" => Object::string_literal("Project 8 foreign annotation"),
                        "AP" => dictionary! {"N" => appearance},
                    };
                    if with_da {
                        annotation.set("DA", Object::string_literal("/Helv 12 Tf 0 0 0 rg"));
                    }
                    let id = document.add_object(annotation);
                    document
                        .get_dictionary_mut(page_id)
                        .unwrap()
                        .set("Annots", vec![Object::Reference(id)]);
                    let destination_page = if moved {
                        let pages_id = document
                            .get_dictionary(page_id)
                            .unwrap()
                            .get(b"Parent")
                            .unwrap()
                            .as_reference()
                            .unwrap();
                        let second_page = document.add_object(dictionary! {
                            "Type" => "Page", "Parent" => pages_id,
                            "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                            "Rotate" => page_rotation,
                        });
                        document.get_dictionary_mut(pages_id).unwrap().set(
                            "Kids",
                            vec![Object::Reference(page_id), Object::Reference(second_page)],
                        );
                        document
                            .get_dictionary_mut(pages_id)
                            .unwrap()
                            .set("Count", 2);
                        1
                    } else {
                        0
                    };
                    let paths = RemovePdfFilesOnDrop([
                        temp_pdf_path("refuse-foreign-input"),
                        temp_pdf_path("refuse-foreign-output"),
                        temp_pdf_path("refuse-foreign-mutations").with_extension("json"),
                    ]);
                    let mut original = Vec::new();
                    document.save_to(&mut original).unwrap();
                    write(&paths.0[0], &original).unwrap();
                    write(&paths.0[1], &original).unwrap();
                    let marker_rect = match page_rotation {
                        90 => {
                            serde_json::json!({"left": 0.5, "top": 1.0/6.0, "width": 0.05, "height": 0.5})
                        }
                        270 => {
                            serde_json::json!({"left": 0.45, "top": 1.0/3.0, "width": 0.05, "height": 0.5})
                        }
                        _ => {
                            serde_json::json!({"left": 1.0/6.0, "top": 0.45, "width": 0.5, "height": 0.05})
                        }
                    };
                    write(&paths.0[2], serde_json::to_vec(&serde_json::json!({
                    "geometryUpdates": [{
                        "objectNumber": id.0, "generationNumber": id.1, "pageIndex": destination_page,
                        "markerRect": marker_rect,
                    }],
                    "textBoxes": [{
                        "pageIndex": destination_page, "stableKey": "foreign-text",
                        "annotationId": by_reference.then(|| format!("{} {} R", id.0, id.1)),
                        "text": "must not replace the appearance",
                        "rect": [100.0, 400.0, 400.0, 440.0], "rotation": 0, "fontSize": 12.0,
                        "color": [0, 0, 0],
                    }],
                })).unwrap()).unwrap();
                    let result = crate::test_requests::execute(Op::SaveMutations, &[&paths.0[0]], Some(&paths.0[1]), 0, &[], &crate::test_requests::mutation_payload(&paths.0[2], "D:20261010000000Z"));
                    match result {
                        Ok(_) => accepted.push((
                            page_rotation,
                            annotation_rotation,
                            with_da,
                            by_reference,
                            append,
                            moved,
                        )),
                        Err(error) => {
                            assert!(error.to_string().contains("is read-only"), "{error}");
                            assert_eq!(read(&paths.0[0]).unwrap(), original);
                            assert_eq!(read(&paths.0[1]).unwrap(), original);
                        }
                    }
                }
            }
        }
    }
    assert!(
        accepted.is_empty(),
        "foreign targets were rewritten: {accepted:?}"
    );
}

#[test]
fn updates_foreign_text_box_in_place_and_preserves_unowned_keys_and_popup() {
    let (mut document, page_id) = create_test_document();
    let old_appearance = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
        },
        // Its producer paints the /C fill in its own appearance.
        b"q 0.2 0.3 0.4 rg 0 0 10 10 re f Q".to_vec(),
    ));
    let popup_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
        "Contents" => Object::string_literal("foreign popup"),
        "Rect" => vec![20.into(), 60.into(), 100.into(), 80.into()],
        "P" => page_id,
    });
    let foreign_text = document.add_object(Object::string_literal("foreign text"));
    let foreign_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![20.into(), 30.into(), 160.into(), 80.into()],
        "NM" => Object::string_literal("foreign-text-box"),
        "Contents" => foreign_text,
        "T" => Object::string_literal("Foreign author"),
        "CreationDate" => Object::string_literal("D:20260101000000Z"),
        "M" => Object::string_literal("D:20260102000000Z"),
        "DA" => Object::string_literal("/Courier 12 Tf 0.2 0.3 0.4 rg 2 Tc 3 Tr"),
        // A producer's fill in the text colour: unusual, but its own.
        "C" => vec![0.2.into(), 0.3.into(), 0.4.into()],
        "AP" => dictionary! {
            "N" => old_appearance,
            "R" => Object::string_literal("rollover"),
            "D" => Object::string_literal("down"),
            "UnknownAP" => Object::Integer(42),
        },
        "RC" => Object::string_literal("<b>foreign rich text</b>"),
        "DS" => Object::string_literal("font: Courier"),
        "Q" => Object::Integer(2),
        "Border" => vec![1.into(), 2.into(), 3.into(), 4.into()],
        "BS" => dictionary! {"W" => 7},
        "IC" => vec![0.1.into(), 0.2.into(), 0.3.into()],
        "CL" => vec![1.into(), 2.into(), 3.into(), 4.into()],
        "IT" => Object::Name(b"FreeTextTypeWriter".to_vec()),
        "Popup" => popup_id,
        "UnknownKey" => Object::string_literal("keep me"),
        "P" => page_id,
    });
    document
        .get_dictionary_mut(popup_id)
        .unwrap()
        .set("Parent", Object::Reference(foreign_id));
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(foreign_id), Object::Reference(popup_id)]);
    let before = document.get_dictionary(foreign_id).unwrap().clone();
    let before_popup = document.get_dictionary(popup_id).unwrap().clone();
    let before_ap = before.get(b"AP").unwrap().as_dict().unwrap().clone();

    let input_path = temp_pdf_path("foreign-text-box-input");
    let output_path = temp_pdf_path("foreign-text-box-output");
    let _cleanup = RemovePdfFilesOnDrop([input_path.clone(), output_path.clone()]);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    write(&input_path, &bytes).unwrap();
    write(&output_path, &bytes).unwrap();
    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            text_boxes: vec![TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
                page_index: 0,
                stable_key: "foreign-text-box".to_string(),
                annotation_id: Some(format!("{} {} R", foreign_id.0, foreign_id.1)),
                text: "edited foreign text".to_string(),
                rect: [20.0, 25.0, 160.0, 80.0],
                rotation: 0,
                font_size: 18.0,
                color: [17, 24, 39],
                author: None,
                created_at: None,
                modified_at: None,
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260831130000Z",
    )
    .unwrap();

    let loaded = Document::load(&output_path).unwrap();
    let after = loaded.get_dictionary(foreign_id).unwrap();
    assert_unowned_keys_unchanged(
        &before,
        after,
        &[b"Rect", b"Contents", b"RC", b"M", b"Rotate", b"DA", b"AP", b"EVBTextGeometry"],
    )
    .unwrap();
    assert!(!after.has(b"RC"), "it still held the old text");
    assert_eq!(pdf_string_to_text(after.get(b"T").unwrap()).as_deref(), Some("Foreign author"));
    assert_eq!(
        pdf_string_to_text(after.get(b"CreationDate").unwrap()).as_deref(),
        Some("D:20260101000000Z")
    );
    assert!(after.get(b"Popup").is_ok());
    let after_ap = after.get(b"AP").unwrap().as_dict().unwrap();
    assert_eq!(after_ap.get(b"R").unwrap(), before_ap.get(b"R").unwrap());
    assert_eq!(after_ap.get(b"D").unwrap(), before_ap.get(b"D").unwrap());
    assert_eq!(
        after_ap.get(b"UnknownAP").unwrap(),
        before_ap.get(b"UnknownAP").unwrap()
    );
    let da = String::from_utf8_lossy(after.get(b"DA").unwrap().as_str().unwrap());
    assert!(da.contains("2 Tc 3 Tr"));
    assert!(da.contains("0.0667 0.0941 0.1529 rg"));
    // Its 7 pt border keeps the colour it was drawn in, the old text colour,
    // and the text fits inside it at the size the DA records.
    assert!(da.trim_end().ends_with("0.2 0.3 0.4 RG"), "{da}");
    assert_eq!(
        crate::text_box_appearance::default_appearance(&loaded, after)
            .and_then(|parsed| parsed.stroke),
        Some(vec![0.2, 0.3, 0.4]),
        "{da}"
    );
    let normal = loaded.get_object(after_ap.get(b"N").unwrap().as_reference().unwrap()).unwrap();
    let content = String::from_utf8(normal.as_stream().unwrap().decompressed_content().unwrap()).unwrap();
    assert!(content.starts_with("q 0.2 0.3 0.4 rg 20 25 140 55 re f Q\nq\n0.2 0.3 0.4 RG 7 w"), "{content}");
    let drawn = content.split_once(" Tf").unwrap().0.rsplit(' ').next().unwrap();
    assert!(drawn.parse::<f64>().unwrap() < 18.0 && da.contains(&format!("/Courier {drawn} Tf")), "{da}");
    assert_eq!(loaded.get_dictionary(popup_id).unwrap(), &before_popup);
    // The editor reopens it with the same frame. A dashed border is not one
    // the editor draws, so such a label keeps its producer's appearance.
    let entries = collect_parsed_annotations(&loaded, "D:20260831130000Z").unwrap();
    let PdfAnnotationParseEntry::TextBox(reopened) = &entries[0] else { panic!("{:?}", entries[0]) };
    let frame = reopened.frame.as_ref().unwrap();
    let border = (frame.border_width, frame.border_color.as_deref(), frame.background.as_deref());
    assert_eq!((frame.insets, border), ([0.0; 4], (7.0, Some("#334d66"), Some("#334d66"))));
    // A /C in the text colour of a box EVB saved is what EVB once wrote there
    // as the label's colour, not a fill: the next Save drops it.
    let mut legacy = loaded.clone();
    legacy.get_dictionary_mut(foreign_id).unwrap().set("C", vec![0.0667.into(), 0.0941.into(), 0.1529.into()]);
    let edit = TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
        page_index: 0, stable_key: "foreign-text-box".to_string(),
        annotation_id: Some(format_pdf_object_ref(foreign_id)), text: "edited foreign text".to_string(),
        rect: [20.0, 25.0, 160.0, 80.0], rotation: 0, font_size: 18.0, color: [200, 0, 0],
        author: None, created_at: None, modified_at: None,
        text_changed: None,
    };
    let edit = NativeMutationsFile { text_boxes: vec![edit], ..NativeMutationsFile::default() };
    apply_native_mutations(&mut legacy, &edit, "D:20260831140000Z").unwrap();
    assert!(legacy.get_dictionary(foreign_id).unwrap().get(b"C").is_err(), "EVB's old /C goes");
    let mut dashed = loaded.clone();
    dashed.get_dictionary_mut(foreign_id).unwrap().set("BS", dictionary! {"W" => 7, "S" => "D"});
    // A dashed label keeps its producer's appearance: the reader gives it as a
    // read-only text box, and the writer refuses to edit it.
    let entries = collect_parsed_annotations(&dashed, "D:20260831130000Z").unwrap();
    assert!(matches!(&entries[0], PdfAnnotationParseEntry::TextBox(label) if label.read_only), "{:?}", entries[0]);
    let refused = apply_native_mutations(&mut dashed, &edit, "D:20260831140000Z").unwrap_err().to_string();
    assert!(refused.contains("is read-only: its border style is not editable"), "{refused}");
    // A producer's black /C whose own appearance strokes a black border and
    // paints no fill is no background. The editor shows a white label, and
    // edits, reopened and edited again, never add a fill.
    let mut unfilled = loaded.clone();
    let stroked = unfilled.add_object(Stream::new(
        dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 140.into(), 55.into()]},
        b"q 2 w 0 0 0 RG 1 1 138 53 re S BT /Helv 12 Tf 0 0 0 rg 8 13 Td (foreign text) Tj ET Q".to_vec(),
    ));
    let label = unfilled.get_dictionary_mut(foreign_id).unwrap();
    label.set("C", vec![0.into(), 0.into(), 0.into()]);
    label.set("DA", Object::string_literal("/Helv 12 Tf 0 g"));
    label.set("BS", dictionary! {"W" => 2, "S" => "S"});
    label.remove(b"Border");
    label.remove(b"EVBTextGeometry");
    label.get_mut(b"AP").unwrap().as_dict_mut().unwrap().set("N", stroked);
    let frame_of = |document: &Document| {
        let entries = collect_parsed_annotations(document, "D:20260831130000Z").unwrap();
        let PdfAnnotationParseEntry::TextBox(label) = &entries[0] else { panic!("{:?}", entries[0]) };
        let frame = label.frame.clone().unwrap();
        (frame.border_width, frame.border_color, frame.background)
    };
    assert_eq!(frame_of(&unfilled), (2.0, Some("#000000".to_string()), None));
    for (text, color) in [("edited once", [245, 158, 11]), ("edited twice", [34, 197, 94])] {
        let edit = TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
            page_index: 0, stable_key: "foreign-text-box".to_string(),
            annotation_id: Some(format_pdf_object_ref(foreign_id)), text: text.to_string(),
            rect: [20.0, 25.0, 160.0, 80.0], rotation: 0, font_size: 12.0, color,
            author: None, created_at: None, modified_at: None,
            text_changed: None,
        };
        let edit = NativeMutationsFile { text_boxes: vec![edit], ..NativeMutationsFile::default() };
        apply_native_mutations(&mut unfilled, &edit, "D:20260831140000Z").unwrap();
        let label = unfilled.get_dictionary(foreign_id).unwrap();
        assert!(label.get(b"C").is_err(), "the /C its appearance never painted goes");
        let normal = label.get(b"AP").unwrap().as_dict().unwrap().get(b"N").unwrap().as_reference().unwrap();
        let content = String::from_utf8(unfilled.get_object(normal).unwrap().as_stream().unwrap().content.clone()).unwrap();
        assert!(!content.contains(" re f") && content.contains("0 G 2 w 1 J 0 j"), "{content}");
        assert_eq!(frame_of(&unfilled), (2.0, Some("#000000".to_string()), None), "it reopens unfilled");
    }
    // An inline image paints a real background: /C stays the label's fill, on
    // screen and through Save.
    let mut inline = loaded.clone();
    let painted = inline.add_object(Stream::new(
        dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 140.into(), 55.into()]},
        b"q 140 0 0 55 0 0 cm BI /W 1 /H 1 /BPC 8 /CS /RGB ID \0\0\0 EI Q BT /Helv 12 Tf 1 1 1 rg 8 13 Td (Fill probe) Tj ET".to_vec(),
    ));
    let label = inline.get_dictionary_mut(foreign_id).unwrap();
    label.set("C", vec![0.into(), 0.into(), 0.into()]);
    label.set("DA", Object::string_literal("/Helv 12 Tf 1 1 1 rg"));
    label.set("BS", dictionary! {"W" => 2, "S" => "S"});
    label.remove(b"Border");
    label.remove(b"EVBTextGeometry");
    label.get_mut(b"AP").unwrap().as_dict_mut().unwrap().set("N", painted);
    assert_eq!(frame_of(&inline).2.as_deref(), Some("#000000"), "the inline image is the label's fill");
    let edit = TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
        page_index: 0, stable_key: "foreign-text-box".to_string(),
        annotation_id: Some(format_pdf_object_ref(foreign_id)), text: "Fill probe".to_string(),
        rect: [20.0, 25.0, 160.0, 80.0], rotation: 0, font_size: 12.0, color: [245, 158, 11],
        author: None, created_at: None, modified_at: None,
        text_changed: None,
    };
    let edit = NativeMutationsFile { text_boxes: vec![edit], ..NativeMutationsFile::default() };
    apply_native_mutations(&mut inline, &edit, "D:20260831140000Z").unwrap();
    let label = inline.get_dictionary(foreign_id).unwrap();
    assert!(label.get(b"C").is_ok(), "the filled label keeps its /C");
    let normal = label.get(b"AP").unwrap().as_dict().unwrap().get(b"N").unwrap().as_reference().unwrap();
    let content = String::from_utf8(inline.get_object(normal).unwrap().as_stream().unwrap().content.clone()).unwrap();
    assert!(content.starts_with("q 0 0 0 rg 20 25 140 55 re f Q"), "{content}");
}

#[test]
fn deletes_text_box_and_its_popup_by_canonical_stable_key() {
    let (mut document, page_id) = create_test_document();
    let popup_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
        "Rect" => vec![10.into(), 10.into(), 20.into(), 20.into()],
        "P" => page_id,
    });
    let text_box_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "NM" => Object::string_literal("delete-text-box"),
        "Rect" => vec![10.into(), 10.into(), 100.into(), 30.into()],
        "Popup" => popup_id,
        "P" => page_id,
    });
    document
        .get_dictionary_mut(popup_id)
        .unwrap()
        .set("Parent", Object::Reference(text_box_id));
    document.get_dictionary_mut(page_id).unwrap().set(
        "Annots",
        vec![Object::Reference(text_box_id), Object::Reference(popup_id)],
    );
    let input_path = temp_pdf_path("delete-text-box-input");
    let output_path = temp_pdf_path("delete-text-box-output");
    let _cleanup = RemovePdfFilesOnDrop([input_path.clone(), output_path.clone()]);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    write(&input_path, &bytes).unwrap();
    write(&output_path, &bytes).unwrap();

    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            deletes: vec![AnnotationDelete {
                page_index: 0,
                object_number: None,
                generation_number: None,
                stable_key: Some("delete-text-box".to_string()),
                created_at: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260831140000Z",
    )
    .unwrap();

    let loaded = Document::load(&output_path).unwrap();
    let page_annotation_refs: Vec<ObjectId> = get_page_annots(&loaded, page_id)
        .unwrap()
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .collect();
    assert!(!page_annotation_refs.contains(&text_box_id));
    assert!(!page_annotation_refs.contains(&popup_id));

}

#[test]
fn updates_imported_free_text_editor_by_pdf_reference_without_duplication() {
    let (mut document, page_id) = create_test_document();
    let imported_ref = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "FreeText",
        "Rect" => vec![20.into(), 30.into(), 180.into(), 80.into()],
        "Contents" => Object::string_literal("original imported text"),
        "DA" => Object::string_literal("/Helv 12 Tf 0 0 0 rg"),
    });
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(imported_ref)]);
    let pdf_path = temp_pdf_path("append-imported-free-text-editor");
    let _cleanup = RemovePdfFilesOnDrop([pdf_path.clone()]);
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();

    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            text_boxes: vec![TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
                page_index: 0,
                stable_key: "pdf-ref-imported".to_string(),
                annotation_id: Some(format_pdf_object_ref(imported_ref)),
                text: "edited imported text".to_string(),
                rect: [20.0, 30.0, 180.0, 80.0],
                rotation: 0,
                font_size: 18.0,
                color: [17, 24, 39],
                author: None,
                created_at: None,
                modified_at: None,
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260829120000+04'00'",
    )
    .unwrap();

    let loaded = Document::load(&pdf_path).unwrap();
    let annots = get_page_annots(&loaded, page_id).unwrap();
    assert_eq!(annots, vec![Object::Reference(imported_ref)]);
    let dict = loaded.get_dictionary(imported_ref).unwrap();
    assert_eq!(
        dict.get(b"Contents").unwrap().as_str().unwrap(),
        encode_pdf_text_string("edited imported text"),
    );
    assert_eq!(
        pdf_string_to_text(dict.get(b"NM").unwrap()).as_deref(),
        Some("pdf-ref-imported"),
    );
    assert!(dict.get(b"AP").is_ok());

}

#[test]
fn incremental_mixed_free_text_mutations_preserve_every_page_annotation() {
    let (mut document, page_id) = create_test_document();
    let pdf_path = temp_pdf_path("append-mixed-free-text-mutations");
    let _cleanup = RemovePdfFilesOnDrop([pdf_path.clone()]);
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();

    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            free_text_notes: vec![FreeTextNote {
                recovery_data: None,
                page_index: 0,
                stable_key: "uid:0:pdfjs_internal_editor_0".to_string(),
                text: "popup note".to_string(),
                text_changed: None,
                marker_rect: MarkerRect {
                    left: 0.1,
                    top: 0.2,
                    width: 0.0016,
                    height: 0.0016,
                },
                author: None,
                color: None,
                created_at: Some(1_787_783_296_280),
                open: false,
            }],
            text_boxes: vec![
                TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
                    page_index: 0,
                    stable_key: "freetext-first".to_string(),
                    annotation_id: None,
                    text: "first editor".to_string(),
                    rect: [2.0, 54.0, 198.0, 80.0],
                    rotation: 0,
                    font_size: 16.0,
                    color: [17, 24, 39],
                    author: None,
                    created_at: None,
                    modified_at: None,
                    text_changed: None,
                },
                TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
                    page_index: 0,
                    stable_key: "freetext-second".to_string(),
                    annotation_id: None,
                    text: "second editor".to_string(),
                    rect: [62.0, 54.0, 119.0, 80.0],
                    rotation: 0,
                    font_size: 16.0,
                    color: [34, 197, 94],
                    author: None,
                    created_at: None,
                    modified_at: None,
                    text_changed: None,
                },
            ],
            ..NativeMutationsFile::default()
        },
        "D:20260826222851+04'00'",
    )
    .unwrap();

    let loaded = Document::load(&pdf_path).unwrap();
    let text_names: Vec<String> = get_page_annots(&loaded, page_id)
        .unwrap()
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .filter_map(|object_id| loaded.get_dictionary(object_id).ok())
        .filter(|dict| annotation_subtype(dict) == "text")
        .filter_map(|dict| dict.get(b"NM").ok().and_then(pdf_string_to_text))
        .collect();
    let free_text_names: Vec<String> = get_page_annots(&loaded, page_id)
        .unwrap()
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .filter_map(|object_id| loaded.get_dictionary(object_id).ok())
        .filter(|dict| annotation_subtype(dict) == "freetext")
        .filter_map(|dict| dict.get(b"NM").ok().and_then(pdf_string_to_text))
        .collect();
    assert_eq!(
        text_names,
        vec!["uid:0:pdfjs_internal_editor_0"]
    );
    assert_eq!(
        free_text_names,
        vec![
            "freetext-first",
            "freetext-second",
        ]
    );

}

#[test]
fn accepts_pdfjs_free_text_border_rounding_past_the_page_edge() {
    let editor = TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
        page_index: 0,
        stable_key: "pdfjs_internal_editor_0".to_string(),
        annotation_id: None,
        text: "saved text".to_string(),
        rect: [20.0, 30.0, 202.0, 60.0],
        rotation: 0,
        font_size: 16.0,
        color: [0, 0, 0],
        author: None,
        created_at: None,
        modified_at: None,
        text_changed: None,
    };
    let page_view = PdfRect {
        x1: 0.0,
        y1: 0.0,
        x2: 200.0,
        y2: 100.0,
    };

    let accepted = validate_text_box_rect(&editor, page_view).unwrap();
    assert_approximately(accepted.x1, 20.0);
    assert_approximately(accepted.y1, 30.0);
    assert_approximately(accepted.x2, 202.0);
    assert_approximately(accepted.y2, 60.0);

    let outside = TextBoxMutation {
                    source: None,
                    original_appearance: None,
        rect: [20.0, 30.0, 205.0, 60.0],
        ..editor
    };
    assert!(validate_text_box_rect(&outside, page_view).is_err());
}

#[test]
fn repeated_free_text_note_append_updates_existing_named_note() {
    let (mut document, page_id) = create_test_document();
    let pdf_path = temp_pdf_path("append-free-text-repeat");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();

    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            updates: Vec::new(),
            free_text_notes: vec![FreeTextNote {
                recovery_data: None,
                page_index: 0,
                stable_key: "uid:0:pdfjs_internal_editor_0".to_string(),
                text: "first text".to_string(),
                text_changed: None,
                marker_rect: MarkerRect {
                    left: 0.1,
                    top: 0.2,
                    width: 0.0016,
                    height: 0.0016,
                },
                author: None,
                color: None,
                created_at: None,
                open: false,
            }],
            deletes: Vec::new(),
            ..NativeMutationsFile::default()
        },
        "D:20260609123456+03'00'",
    )
    .unwrap();
    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            updates: Vec::new(),
            free_text_notes: vec![FreeTextNote {
                recovery_data: None,
                page_index: 0,
                stable_key: "uid:0:pdfjs_internal_editor_0".to_string(),
                text: "second text".to_string(),
                text_changed: None,
                marker_rect: MarkerRect {
                    left: 0.1,
                    top: 0.2,
                    width: 0.0016,
                    height: 0.0016,
                },
                author: None,
                color: None,
                created_at: None,
                open: false,
            }],
            deletes: Vec::new(),
            ..NativeMutationsFile::default()
        },
        "D:20260609123500+03'00'",
    )
    .unwrap();

    let loaded = Document::load(&pdf_path).unwrap();
    let annots = get_page_annots(&loaded, page_id).unwrap();
    let text_refs: Vec<ObjectId> = annots
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .filter(|object_id| {
            loaded
                .get_dictionary(*object_id)
                .map(|dict| annotation_subtype(dict) == "text")
                .unwrap_or(false)
        })
        .collect();

    assert_eq!(text_refs.len(), 1);
    assert_eq!(
        string_bytes(&loaded, text_refs[0], b"Contents"),
        encode_pdf_text_string("second text")
    );

    let _ = remove_file(pdf_path);
}

#[test]
fn same_page_free_text_batch_indexes_initial_annots_once_and_preserves_order() {
    let (mut document, page_id) = create_test_document();
    let mut initial_refs = Vec::new();
    for index in 0..24 {
        let annot_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "NM" => Object::string_literal(format!("evb-note:existing-{index}")),
            "Contents" => Object::string_literal("old"),
        });
        initial_refs.push(annot_id);
    }
    document
        .get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Annots",
            Object::Array(
                initial_refs
                    .iter()
                    .copied()
                    .map(Object::Reference)
                    .collect(),
            ),
        );

    let notes: Vec<FreeTextNote> = (0..28)
        .map(|index| FreeTextNote {
            recovery_data: None,
            page_index: 0,
            stable_key: format!("existing-{index}"),
            text: format!("updated-{index}"),
            text_changed: None,
            marker_rect: MarkerRect {
                left: 0.1,
                top: 0.2,
                width: 0.2,
                height: 0.1,
            },
            author: None,
            color: None,
            created_at: None,
            open: false,
        })
        .collect();
    let mut annotation_visits = 0;

    upsert_text_notes_with_counter(
        &mut document,
        notes.iter(),
        "D:20260609123456Z",
        &mut annotation_visits,
        &mut None,
    )
    .unwrap();

    let final_refs: Vec<ObjectId> = get_page_annots(&document, page_id)
        .unwrap()
        .iter()
        .map(|object| object.as_reference().unwrap())
        .collect();
    assert_eq!(annotation_visits, initial_refs.len());
    assert_eq!(&final_refs[..initial_refs.len()], initial_refs.as_slice());
    assert_eq!(final_refs.len(), initial_refs.len() * 2 + 4 * 2);
    for (index, annot_id) in initial_refs.iter().enumerate() {
        assert_eq!(
            string_bytes(&document, *annot_id, b"Contents"),
            encode_pdf_text_string(&format!("updated-{index}"))
        );
    }
}

#[test]
fn incremental_same_batch_duplicate_note_reuses_the_indexed_annotation() {
    let (mut document, page_id) = create_test_document();
    let pdf_path = temp_pdf_path("incremental-free-text-same-batch");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, original_bytes).unwrap();
    let mut incremental = IncrementalDocument::load(&pdf_path).unwrap();
    let notes: Vec<FreeTextNote> = ["first", "second"]
        .into_iter()
        .map(|text| FreeTextNote {
            recovery_data: None,
            page_index: 0,
            stable_key: "same-batch".to_string(),
            text: text.to_string(),
            text_changed: None,
            marker_rect: MarkerRect {
                left: 0.1,
                top: 0.2,
                width: 0.2,
                height: 0.1,
            },
            author: None,
            color: None,
            created_at: None,
            open: false,
        })
        .collect();
    let mut annotation_visits = 0;

    upsert_text_notes_with_counter(
        &mut incremental,
        notes.iter(),
        "D:20260609123456Z",
        &mut annotation_visits,
        &mut None,
    )
    .unwrap();

    let revision = &incremental;
    let annots = get_page_annots(revision, page_id).unwrap();
    let text_refs: Vec<ObjectId> = annots
        .iter()
        .filter_map(|object| object.as_reference().ok())
        .filter(|object_id| {
            revision
                .dictionary(*object_id)
                .map(|dict| annotation_subtype(dict) == "text")
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(annotation_visits, 0);
    assert_eq!(text_refs.len(), 1);
    assert_eq!(
        revision
            .dictionary(text_refs[0])
            .unwrap()
            .get(b"Contents")
            .ok()
            .and_then(pdf_string_to_text)
            .as_deref(),
        Some("second")
    );

    let _ = remove_file(pdf_path);
}

#[test]
fn appended_revision_reads_written_objects_over_the_untouched_base_revision() {
    let (mut document, target_id, _) = create_test_note_pdf();
    let pdf_path = temp_pdf_path("appended-revision-overlay");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();

    let mut incremental = IncrementalDocument::load(&pdf_path).unwrap();
    update_note_text(
        &mut incremental,
        &[NoteTextUpdate {
            object_number: target_id.0,
            generation_number: target_id.1,
            text: "overlaid text".to_string(),
            text_changed: None,
        }],
        "D:20260609123456Z",
    )
    .unwrap();

    let revision = &incremental;
    let catalog_id = revision.root_id().unwrap();
    assert!(!incremental.new_document.objects.contains_key(&catalog_id));
    assert_eq!(
        revision
            .dictionary(catalog_id)
            .unwrap()
            .get(b"Type")
            .unwrap()
            .as_name()
            .unwrap(),
        b"Catalog"
    );
    assert_eq!(
        revision
            .dictionary(target_id)
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_str()
            .unwrap(),
        encode_pdf_text_string("overlaid text").as_slice()
    );
    assert_eq!(revision.page_ids().len(), 1);

    let _ = remove_file(pdf_path);
}

#[test]
fn appended_revision_postconditions_reject_text_that_was_not_written() {
    let (mut document, target_id, _) = create_test_note_pdf();
    let pdf_path = temp_pdf_path("appended-revision-mismatch");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();

    let mut incremental = IncrementalDocument::load(&pdf_path).unwrap();
    update_note_text(
        &mut incremental,
        &[NoteTextUpdate {
            object_number: target_id.0,
            generation_number: target_id.1,
            text: "written text".to_string(),
            text_changed: None,
        }],
        "D:20260609123456Z",
    )
    .unwrap();

    let error = validate_appended_revision_postconditions(
        &incremental,
        &NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: target_id.0,
                generation_number: target_id.1,
                text: "some other text".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        },
        "D:20260609123456Z",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("Contents did not match requested text"));

    let _ = remove_file(pdf_path);
}



#[test]
fn append_compares_a_seeded_output_past_the_first_read_chunk() {
    let (mut document, target_id, _) = create_test_note_pdf();
    document.add_object(Object::Stream(Stream::new(
        dictionary! {},
        vec![b'p'; 96 * 1024],
    )));
    let input_path = temp_pdf_path("append-seed-chunked-input");
    let output_path = temp_pdf_path("append-seed-chunked-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    assert!(original_bytes.len() > 64 * 1024);
    write(&input_path, &original_bytes).unwrap();

    let mut divergent_bytes = original_bytes.clone();
    divergent_bytes[70 * 1024] ^= 0xff;
    write(&output_path, &divergent_bytes).unwrap();
    let mutations = NativeMutationsFile {
        updates: vec![NoteTextUpdate {
            object_number: target_id.0,
            generation_number: target_id.1,
            text: "chunked seed".to_string(),
            text_changed: None,
        }],
        ..NativeMutationsFile::default()
    };
    let error = append_native_mutations(&input_path, &output_path, &mutations, "D:20260609123456Z")
        .unwrap_err()
        .to_string();
    assert!(error.contains("byte-for-byte copy"));

    write(&output_path, &original_bytes).unwrap();
    append_native_mutations(&input_path, &output_path, &mutations, "D:20260609123456Z").unwrap();
    let appended_bytes = read(&output_path).unwrap();
    assert!(appended_bytes.starts_with(&original_bytes));
    assert!(appended_bytes.len() > original_bytes.len());

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn reports_an_unreadable_append_payload_as_an_invalid_request() {
    let (mut document, _, _) = create_test_note_pdf();
    let pdf_path = temp_pdf_path("append-invalid-payload");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();
    let mutations_path = pdf_path.with_extension("mutations.json");
    write(&mutations_path, b"{\"updates\":\"not-a-list\"}").unwrap();

    let error = crate::test_requests::execute(Op::SaveMutations, &[&pdf_path], Some(&pdf_path), 0, &[], &crate::test_requests::mutation_payload(&mutations_path, "D:20260609123456Z"))
    .unwrap_err();
    assert_eq!(
        evb_native_support::NativeErrorEnvelope::from_error(error.as_ref()).code,
        NativeErrorCode::InvalidRequest
    );

    let _ = remove_file(pdf_path);
    let _ = remove_file(mutations_path);
}

#[test]
fn unicode_text_boxes_append_reopen_with_verified_font_subsets() {
    let (mut document, page_id) = create_test_document();
    let pdf_path = temp_pdf_path("unicode-text-box-font-reuse");
    let _cleanup = RemovePdfFilesOnDrop([pdf_path.clone()]);
    let mut original = Vec::new();
    document.save_to(&mut original).unwrap();
    write(&pdf_path, &original).unwrap();
    for (index, text) in ["Cafe\u{301} Привет שָׁלוֹם", "العَرَبِيَّة Latin 123\nשלום", "ܫܠܵܡܵܐ", "בְּרֵאשִׁ֖ית", "بَسْمِ لَا بــِسْمِ"].iter().enumerate() {
        let before = fs::read(&pdf_path).unwrap();
        let editor = TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
                page_index: 0,
                stable_key: format!("unicode-{index}"),
                annotation_id: None,
                text: text.to_string(),
                rect: [10.0, 10.0, 180.0, 90.0],
                rotation: 0,
                font_size: 16.0,
                color: [17, 24, 39],
                author: None,
                created_at: None,
                modified_at: None,
            text_changed: None,
        };
        let mutations = NativeMutationsFile { text_boxes: vec![editor], ..NativeMutationsFile::default() };
        append_native_mutations(&pdf_path, &pdf_path, &mutations, "D:20260908000000Z").unwrap();
        let saved_bytes = fs::read(&pdf_path).unwrap();
        assert_eq!(&saved_bytes[..before.len()], before.as_slice());
        let saved = Document::load(&pdf_path).unwrap();
        let annots = get_page_annots(&saved, page_id).unwrap();
        assert_eq!(annots.len(), index + 1);
        let annotation = saved.get_dictionary(annots[index].as_reference().unwrap()).unwrap();
        assert_eq!(annotation.get(b"Contents").ok().and_then(pdf_string_to_text).as_deref(), Some(*text));
        let appearance = saved.resolved(annotation.get(b"AP").unwrap()).unwrap().as_dict().unwrap();
        let normal = saved.resolved(appearance.get(b"N").unwrap()).unwrap().as_stream().unwrap();
        let resources = saved.resolved(normal.dict.get(b"Resources").unwrap()).unwrap().as_dict().unwrap();
        let fonts = saved.resolved(resources.get(b"Font").unwrap()).unwrap().as_dict().unwrap();
        for (name, font) in fonts.iter() {
            let index = std::str::from_utf8(name).unwrap().trim_start_matches("TextFont").parse::<usize>().unwrap();
            let font = saved.resolved(font).unwrap().as_dict().unwrap();
            let descendant = saved.resolved(&font.get(b"DescendantFonts").unwrap().as_array().unwrap()[0]).unwrap().as_dict().unwrap();
            let descriptor = saved.resolved(descendant.get(b"FontDescriptor").unwrap()).unwrap().as_dict().unwrap();
            let program = saved.resolved(descriptor.get(b"FontFile2").unwrap()).unwrap().as_stream().unwrap().decompressed_content().unwrap();
            assert!(program.len() < crate::text_box_font::FONTS[index].len(), "only used glyph outlines are embedded");
            assert!(!saved.resolved(descendant.get(b"CIDToGIDMap").unwrap()).unwrap().as_stream().unwrap().decompressed_content().unwrap().is_empty());
        }
    }
    // Each face maps one of "A" and a Hebrew accent, none both: the layout would
    // draw the cluster in DejaVu Sans with U+FFFD for the accent, so the request
    // is refused before anything is written.
    let editor = serde_json::json!({"pageIndex":0,"stableKey":"split-cluster","text":"A\u{591}","rect":[10,10,180,90],"rotation":0,"fontSize":16,"color":[0,0,0]});
    let request = serde_json::to_vec(&serde_json::json!({"textBoxes": [editor]})).unwrap();
    let error = read_native_mutations_bytes(&request).err().unwrap().to_string();
    assert!(error.contains("U+0591"), "{error}");
}

#[test]
fn text_box_appearance_shrinks_text_that_needs_more_lines_than_its_box() {
    // The editor sizes a box to the text it shows. A box one line high whose
    // saved text would wrap keeps every glyph inside its clip, at a smaller size.
    use crate::text_box_font::{layout, LINE_HEIGHT, PADDING_X, PADDING_Y};
    let text = "ܡܲܠܟܹ̈ܐ ܛܵܒܹ̈ܐ";
    let line = &layout(text, f64::MAX, 16.0)[0];
    for (scale, shrinks) in [(1.02, false), (0.97, true)] {
        let width = line.width * scale + 2.0 * PADDING_X * 16.0;
        let height = (LINE_HEIGHT + 2.0 * PADDING_Y) * 16.0;
        let editor = TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
            page_index: 0, stable_key: "fit".to_string(), annotation_id: None, text: text.to_string(),
            rect: [10.0, 10.0, 10.0 + width, 10.0 + height], rotation: 0, font_size: 16.0,
            color: [0, 0, 0], author: None, created_at: None, modified_at: None,
            text_changed: None,
        };
        let rect = PdfRect { x1: 10.0, y1: 10.0, x2: 10.0 + width, y2: 10.0 + height };
        let mut document = Document::with_version("1.7");
        let mut fonts = crate::text_box_font::SharedFonts::default();
        let appearance = crate::annotations::build_text_box_appearance(&mut document, &editor, rect, 0, &mut fonts, None).unwrap();
        let (id, size) = (appearance.object_id, appearance.font_size);
        assert_eq!(size < 16.0, shrinks, "the DA records the size the appearance draws");
        let content = String::from_utf8(document.get_object(id).unwrap().as_stream().unwrap().content.clone()).unwrap();
        let numbers = |suffix| content.lines().filter(move |op: &&str| op.ends_with(suffix))
            .map(|op| op.split_whitespace().filter_map(|token| token.parse().ok()).collect::<Vec<f64>>());
        assert_eq!(numbers("Tj").count(), line.glyphs.len(), "every glyph is drawn");
        for glyph in numbers("Tj") {
            let (x, y) = (glyph[4], glyph[5]);
            assert!((0.0..width).contains(&x) && (0.0..height).contains(&y), "{glyph:?} lies outside the clip");
        }
        assert!(numbers("Tf").all(|size| (size[0] < 16.0) == shrinks), "{content}");
    }
}

#[test]
fn narrow_text_box_keeps_its_size_when_lines_end_in_spaces() {
    // The editor sized this margin box for 15 lines at 22 pt. The spaces that
    // hang at line ends must not make the saved text shrink.
    let editor = TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
        page_index: 0, stable_key: "narrow".to_string(), annotation_id: None,
        text: "A word. A phrase. A word. A phrase. A word. A phrase.".to_string(),
        rect: [540.0, 220.0, 600.6584, 671.7922], rotation: 0, font_size: 22.0,
        color: [17, 24, 39], author: None, created_at: None, modified_at: None,
        text_changed: None,
    };
    let [x1, y1, x2, y2] = editor.rect;
    let geometry = crate::text_box_font::geometry(PdfRect { x1, y1, x2, y2 }, 0, 0).unwrap();
    let text = |width, size| crate::text_box_font::layout(&editor.text, width, size);
    let fonts = &crate::text_box_font::FONTS;
    let (size, lines) = crate::annotations::fit_text_box(
        crate::annotations::TextSizePolicy::Fixed(editor.font_size),
        &geometry,
        fonts,
        text,
        crate::annotations::TextAlignment::Direction,
    );
    assert_eq!((size, lines.len()), (22.0, 15));
}

#[test]
fn edited_foreign_text_boxes_reopen_at_the_size_they_draw_whole() {
    // A 25 x 45 pt foreign "W" at 22 pt, edited for color only, and a foreign
    // DA whose trailing Tf size is malformed. A tool that strips EVB's private
    // keys, as PyMuPDF does, leaves their values null. A DA whose last fill
    // operator is CMYK after an RGB one takes the new colour too.
    for (da, rect, text, fits_at_22, stripped) in [
        ("/Helv 22 Tf 0 0 0 rg", [20.0, 20.0, 45.0, 65.0], "W", false, false),
        ("/Helv 22 Tf 0.2 0.4 0.6 rg /Helv invalid Tf", [20.0, 15.0, 180.0, 90.0], "Edited foreign text", true, false),
        ("/Helv 22 Tf 0 0 0 rg", [20.0, 15.0, 180.0, 90.0], "Stripped label", true, true),
        ("/Helv 22 Tf 1 0 0 rg 0 0 0 1 k", [20.0, 15.0, 180.0, 90.0], "Mixed colour", true, false),
    ] {
        let (mut document, page_id) = create_test_document();
        let mut foreign = dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "NM" => Object::string_literal("foreign"),
            "Rect" => rect.iter().map(|value| Object::Real(*value as f32)).collect::<Vec<_>>(),
            "Contents" => Object::string_literal(text), "DA" => Object::string_literal(da), "P" => page_id,
        };
        if stripped {
            foreign.set("EVBTextGeometry", Object::Null);
        }
        let foreign_id = document.add_object(foreign);
        document.get_dictionary_mut(page_id).unwrap().set("Annots", vec![Object::Reference(foreign_id)]);
        let pdf_path = temp_pdf_path("edited-foreign-text-box");
        let _cleanup = RemovePdfFilesOnDrop([pdf_path.clone()]);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        write(&pdf_path, &bytes).unwrap();
        // Untouched, it opens at the size its own appearance draws.
        let entries = collect_parsed_annotations(&document, "D:20261012000000Z").unwrap();
        let PdfAnnotationParseEntry::TextBox(untouched) = &entries[0] else { panic!("{:?}", entries[0]) };
        assert_eq!(untouched.font_size, 22.0, "{da}");
        let editor = TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
            page_index: 0, stable_key: "foreign".to_string(),
            annotation_id: Some(format!("{} {} R", foreign_id.0, foreign_id.1)), text: text.to_string(), rect: rect.map(|v| v + 1e-5),
            rotation: 0, font_size: 22.0, color: [245, 158, 11], author: None, created_at: None, modified_at: None,
            text_changed: None,
        };
        let mutations = NativeMutationsFile { text_boxes: vec![editor], ..NativeMutationsFile::default() };
        append_native_mutations(&pdf_path, &pdf_path, &mutations, "D:20261012000000Z").unwrap();
        let saved = Document::load(&pdf_path).unwrap();
        let entries = collect_parsed_annotations(&saved, "D:20261012000000Z").unwrap();
        let PdfAnnotationParseEntry::TextBox(reopened) = &entries[0] else { panic!("{:?}", entries[0]) };
        let annotation = saved.get_dictionary(foreign_id).unwrap();
        // The editor resent it a hundred-thousandth of a point off; /Rect and
        // EVB's first layout rectangle keep the producer's numbers.
        let stored = annotation.get(b"EVBTextGeometry").unwrap().as_dict().unwrap().get(b"Rect").unwrap();
        for written in [annotation.get(b"Rect").unwrap(), stored] {
            let PdfRect { x1, y1, x2, y2 } = parse_rect(written).unwrap();
            assert_eq!([x1, y1, x2, y2], rect, "{da}");
        }
        let normal = saved.resolved(saved.resolved(annotation.get(b"AP").unwrap()).unwrap().as_dict().unwrap().get(b"N").unwrap()).unwrap();
        let content = String::from_utf8(normal.as_stream().unwrap().content.clone()).unwrap();
        let drawn: f64 = content.split_once(" Tf").unwrap().0.rsplit(' ').next().unwrap().parse().unwrap();
        assert_eq!((reopened.font_size, drawn == 22.0), (drawn, fits_at_22), "{content}");
        assert_eq!(reopened.color, "#f59e0b", "{da}");
    }
}

#[test]
fn text_boxes_of_one_save_share_one_font_subset() {
    // Each box once embedded its own fonts, with widths and Unicode mappings
    // for every glyph of the program: 200 boxes saved as 21.6 MB.
    let mut sizes = Vec::new();
    for count in [20, 200] {
        let (mut document, _) = create_test_document();
        let pdf_path = temp_pdf_path(&format!("shared-text-box-fonts-{count}"));
        let _cleanup = RemovePdfFilesOnDrop([pdf_path.clone()]);
        let mut original = Vec::new();
        document.save_to(&mut original).unwrap();
        write(&pdf_path, &original).unwrap();
        let text_boxes = (0..count).map(|index| TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
            page_index: 0, stable_key: format!("latin-{index}"), annotation_id: None,
            text: format!("Box {index}: AV office ffi, pp. 12-15"),
            rect: [5.0, 5.0 + f64::from(index % 4) * 22.0, 195.0, 25.0 + f64::from(index % 4) * 22.0],
            rotation: 0, font_size: 12.0, color: [17, 24, 39], author: None, created_at: None, modified_at: None,
            text_changed: None,
        }).collect();
        let mutations = NativeMutationsFile { text_boxes, ..NativeMutationsFile::default() };
        append_native_mutations(&pdf_path, &pdf_path, &mutations, "D:20261012000000Z").unwrap();
        let saved = Document::load(&pdf_path).unwrap();
        let programs = saved.objects.values().filter(|object| object.as_dict().is_ok_and(|dict| dict.has(b"FontFile2"))).count();
        assert_eq!(programs, 1, "{count} Latin boxes share one DejaVu Sans subset");
        for object in saved.objects.values().filter_map(|object| object.as_dict().ok()) {
            if let Ok(widths) = object.get(b"W").and_then(Object::as_array) {
                assert!(widths.len() < 2 * 64, "widths list only the drawn glyphs");
            }
        }
        sizes.push(fs::metadata(&pdf_path).unwrap().len());
    }
    // The base revision's single complete DejaVu Sans made 200 boxes 0.87 MB.
    assert!(sizes[1] - sizes[0] < 180 * 2_500, "{sizes:?}");
    assert!(sizes[1] < 870_000, "{sizes:?}");
}

#[test]
fn text_box_rotation_preserves_canonical_rect_for_every_page_rotation() {
    for page_rotation in [0, 90, 180, 270] {
        for rotation in [0, 90, 180, 270] {
            let (mut document, page_id) = create_test_document();
            document.get_dictionary_mut(page_id).unwrap().set("Rotate", page_rotation);
            let editor = TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
                page_index: 0, stable_key: "rotated-text".to_string(), annotation_id: None,
                text: "Привет שלום".to_string(), rect: [60.0, 25.0, 140.0, 75.0], rotation,
                font_size: 10.0, color: [0, 0, 0], author: None, created_at: None, modified_at: None,
                text_changed: None,
            };
            let mutation = NativeMutationsFile { text_boxes: vec![editor], ..Default::default() };
            apply_native_mutations(&mut document, &mutation, "D:20260908000000Z").unwrap();
            validate_text_box_document_postconditions(&document, &mutation.text_boxes, "D:20260908000000Z").unwrap();
            let parsed = collect_parsed_annotations(&document, "D:20260908000000Z").unwrap();
            let text = parsed.iter().find_map(|entry| match entry { PdfAnnotationParseEntry::TextBox(value) => Some(value), _ => None }).unwrap();
            assert_eq!(text.rotation, i64::from(rotation));
            let expected = pdf_rect_to_marker_rect(PdfRect { x1: 60.0, y1: 25.0, x2: 140.0, y2: 75.0 },
                resolve_page_view(&document, page_id).unwrap(), page_rotation).unwrap();
            assert_approximately(text.rect.left, expected.left);
            assert_approximately(text.rect.top, expected.top);
            assert_approximately(text.rect.width, expected.width);
            assert_approximately(text.rect.height, expected.height);
            let id = get_page_annots(&document, page_id).unwrap()[0].as_reference().unwrap();
            // Another program gives the turned box a border, a fill and /RD. A
            // colour edit keeps them, with mitred corners, and fits the text
            // inside on whichever sides the box faces.
            let dict = document.get_dictionary_mut(id).unwrap();
            dict.set("BS", dictionary! {"W" => 3});
            dict.set("C", vec![1.into(), 1.into(), 0.85.into()]);
            dict.set("RD", vec![1.into(), 2.into(), 3.into(), 4.into()]);
            // The editor resends the unmoved box, and its marker as a note's
            // geometry, a hundred-thousandth of a point off; its written
            // geometry stays exactly as it was.
            let geometry = |dict: &Dictionary| (dict.get(b"Rect").unwrap().clone(), dict.get(b"EVBTextGeometry").unwrap().clone());
            let written = geometry(dict);
            let recolour = TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
                page_index: 0, stable_key: "rotated-text".to_string(), annotation_id: None,
                text: "Привет שלום".to_string(), rect: [60.00001, 25.0, 139.99998, 75.0], rotation,
                font_size: 10.0, color: [200, 0, 0], author: None, created_at: None, modified_at: None,
                text_changed: None,
            };
            let marker_rect = MarkerRect { left: text.rect.left + 2e-8, ..text.rect };
            let marker = NoteGeometryUpdate { object_number: id.0, generation_number: id.1, page_index: 0, marker_rect, color: None, open: None };
            let recolour = NativeMutationsFile { geometry_updates: vec![marker], text_boxes: vec![recolour], ..Default::default() };
            apply_native_mutations(&mut document, &recolour, "D:20260908000000Z").unwrap();
            let dict = document.get_dictionary(id).unwrap();
            assert_eq!(geometry(dict), written);
            let normal = dict.get(b"AP").unwrap().as_dict().unwrap().get(b"N").unwrap().as_reference().unwrap();
            let content = String::from_utf8(document.get_object(normal).unwrap().as_stream().unwrap().content.clone()).unwrap();
            // /RD and the border apply to /Rect's own left, bottom, right and top.
            let r = parse_rect(dict.get(b"Rect").unwrap()).unwrap();
            let (x, y, w, h) = (r.x1 + 1.0, r.y1 + 2.0, r.width() - 4.0, r.height() - 6.0);
            let fill = format!("q 1 1 0.85 rg {} re f Q\n", format_operands(&[x, y, w, h]));
            let stroke = format_operands(&[x + 1.5, y + 1.5, w - 3.0, h - 3.0]);
            assert!(content.starts_with(&fill), "{content}");
            assert!(content.contains(&format!("0 0 0 RG 3 w 1 J 0 j\n{stroke} re S\n")), "{content}");
            let numbers = |line: &str| line.split_whitespace().filter_map(|n| n.parse().ok()).collect::<Vec<f64>>();
            let lines: Vec<&str> = content.lines().collect();
            let at = lines.iter().position(|line| line.ends_with(" re W n")).unwrap();
            let (matrix, clip) = (numbers(lines[at - 1]), numbers(lines[at]));
            let matrix = crate::split_pages::PdfMatrix::from_values(matrix.try_into().unwrap());
            let text_box = matrix.bounds(PdfRect { x1: 0.0, y1: 0.0, x2: clip[2], y2: clip[3] });
            let inside = [(text_box.x1, x + 3.0), (text_box.y1, y + 3.0), (text_box.x2, x + w - 3.0), (text_box.y2, y + h - 3.0)];
            for (actual, expected) in inside {
                assert_approximately(actual, expected);
            }
            let parsed = collect_parsed_annotations(&document, "D:20260908000000Z").unwrap();
            let text = parsed.iter().find_map(|entry| match entry { PdfAnnotationParseEntry::TextBox(value) => Some(value), _ => None }).unwrap();
            // The reader gives the page's upright sides; the editor turns them
            // clockwise with the box, a quarter at a time.
            let insets = text.frame.as_ref().unwrap().insets;
            let [top, right, bottom, left] = [0, 1, 2, 3].map(|side| insets[(side + usize::from(rotation / 90)) % 4]);
            let (width, height) = if page_rotation % 180 == 0 { (80.0, 50.0) } else { (50.0, 80.0) };
            assert_approximately(clip[2], width - left - right - 6.0);
            assert_approximately(clip[3], height - top - bottom - 6.0);
            let dict = document.get_dictionary_mut(id).unwrap();
            // An external viewer moved the visible annotation, leaving EVB's
            // private geometry stale. It must never override that external edit.
            dict.set("Rect", rect_object(PdfRect { x1: 61.0, y1: 26.0, x2: 141.0, y2: 76.0 }));
            let parsed = collect_parsed_annotations(&document, "D:20260908000000Z").unwrap();
            assert!(!parsed.iter().any(|entry| matches!(entry, PdfAnnotationParseEntry::TextBox(_))));
        }
    }
}

#[test]
fn rotated_text_box_accepts_canonical_rect_outside_page_when_visible_bounds_fit() {
    let (mut document, _) = create_test_document();
    let editor = TextBoxMutation {
                    source: None,
                    original_appearance: None,
                    page_rotation: None,
        page_index: 0, stable_key: "rotated-edge-text".to_string(), annotation_id: None,
        text: "Edge".to_string(), rect: [-15.0, 40.0, 65.0, 60.0], rotation: 90,
        font_size: 10.0, color: [0, 0, 0], author: None, created_at: None, modified_at: None,
        text_changed: None,
    };
    let mutation = NativeMutationsFile { text_boxes: vec![editor], ..Default::default() };
    apply_native_mutations(&mut document, &mutation, "D:20260908000000Z").unwrap();
    let parsed = collect_parsed_annotations(&document, "D:20260908000000Z").unwrap();
    let text = parsed.iter().find_map(|entry| match entry { PdfAnnotationParseEntry::TextBox(value) => Some(value), _ => None }).unwrap();
    assert_approximately(text.rect.left, -0.075);
    assert_approximately(text.rect.width, 0.4);
}

#[test]
fn unsupported_imported_text_rotation_stays_foreign_without_blocking_other_annotations() {
    let (mut document, page_id) = create_test_document();
    let unsupported = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "NM" => Object::string_literal("diagonal-text"),
        "Rect" => vec![Object::Integer(10), Object::Integer(10), Object::Integer(80), Object::Integer(40)],
        "Rotate" => 45, "Contents" => Object::string_literal("Keep the foreign appearance"),
        "DA" => Object::string_literal("/Helv 12 Tf 0 0 0 rg"),
    });
    document.get_dictionary_mut(page_id).unwrap().set("Annots", vec![Object::Reference(unsupported)]);
    let parsed = collect_parsed_annotations(&document, "D:20260908000000Z").unwrap();
    assert!(matches!(&parsed[0], PdfAnnotationParseEntry::Foreign(value) if value.name == "diagonal-text"));
}

#[test]
fn metadata_free_freetext_on_a_swapped_page_stays_foreign() {
    for page_rotation in [0, 90, 180, 270] {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => rect_object(PdfRect { x1: 0.0, y1: 0.0, x2: 600.0, y2: 800.0 }),
            "Rotate" => page_rotation,
        });
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1,
            },
        );
        let catalog_id =
            document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
        document.trailer.set("Root", catalog_id);
        // An ordinary horizontal 300x40 FreeText written by another viewer.
        let annotation_id = document.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "FreeText", "P" => page_id,
            "Rect" => rect_object(PdfRect { x1: 100.0, y1: 400.0, x2: 400.0, y2: 440.0 }),
            "Contents" => Object::string_literal("Project 8 foreign annotation"),
            "DA" => Object::string_literal("/Helv 12 Tf 0 0 0 rg"),
        });
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(annotation_id)]);
        let entries =
            crate::annotation_parse::collect_parsed_annotations(&document, "D:20261010000000Z")
                .unwrap();
        let [entry] = entries.as_slice() else {
            panic!("expected one annotation, got {entries:?}");
        };
        // Only the unrotated page keeps an editable layout; every rotated page,
        // 180 included, fails closed because the layout is not recoverable.
        match (page_rotation, entry) {
            (90 | 180 | 270, PdfAnnotationParseEntry::Foreign(_))
            | (0, PdfAnnotationParseEntry::TextBox(_)) => {}
            _ => panic!("page {page_rotation} classified unexpectedly: {entry:?}"),
        }
    }
}

#[test]
fn print_layout_draws_a_text_note_without_appearance_for_any_standard_icon() {
    for icon in ["Note", "Comment", "Help", "Key", "NewParagraph", "Paragraph", "Insert"] {
        let (mut document, page_id) = create_test_document();
        let annot_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Name" => icon,
            "Rect" => vec![20.into(), 20.into(), 40.into(), 40.into()],
            "F" => 4,
        });
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(annot_id)]);

        build_print_layout(&mut document, None, PrintViewMode::Single, PrintOrientation::Auto)
            .unwrap_or_else(|error| panic!("/{icon} note failed to print: {error}"));
        assert!(
            print_annotation_appearance(&document).is_some(),
            "/{icon} note was not drawn"
        );
    }
}

#[test]
fn appearance_projection_matches_both_saved_writers_with_source_settlement_and_raw_rd() {
    let fixture = Document::load_mem(include_bytes!("../../../../tests/fixtures/electron/semtext/asymmetric-frame.pdf")).unwrap();
    let fixture = collect_parsed_annotations(&fixture, "").unwrap();
    let fixture = serde_json::to_value(&fixture[0]).unwrap();
    assert_eq!(fixture["source"]["rawRD"], serde_json::json!([1.0,2.0,7.0,12.0]));
    for append in [false, true] {
        for page_rotation in [0, 90, 180, 270] {
            for (rect, rd) in [([60.00001,25.0,139.99999,75.0], [1.0,2.0,3.0,4.0]), ([30.0,25.0,170.0,75.0], [60.0,0.0,60.0,0.0])] {
                let (mut document, page) = create_test_document();
                document.get_dictionary_mut(page).unwrap().set("Rotate", page_rotation);
                document.get_dictionary_mut(page).unwrap().set("UserUnit", 2);
                let source_ap = document.add_object(Stream::new(dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![60.into(),25.into(),140.into(),75.into()]}, b"q 0.8 g 60 25 80 50 re f Q".to_vec()));
                let id = document.add_object(dictionary! {
                    "Type" => "Annot", "Subtype" => "FreeText", "NM" => Object::string_literal("projection"), "P" => page,
                    "Rect" => vec![60.into(),25.into(),140.into(),75.into()], "Contents" => Object::string_literal("Original"),
                    "DA" => Object::string_literal("/Helv 18 Tf 0.2 g 0.1 0.2 0.3 0.4 K"), "C" => vec![0.8.into()],
                    "BS" => dictionary! {"W" => 1.5}, "RD" => rd.map(number_object).to_vec(), "AP" => dictionary! {"N" => source_ap},
                });
                crate::text_box_font::write_editor_geometry(document.get_dictionary_mut(id).unwrap(), [60.0,25.0,140.0,75.0], 0, page_rotation, PdfRect {x1:60.0,y1:25.0,x2:140.0,y2:75.0});
                document.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(id)]);
                let parsed = collect_parsed_annotations(&document, "").unwrap();
                let PdfAnnotationParseEntry::TextBox(source) = &parsed[0] else { panic!("{:?}", parsed[0]) };
                let descriptor = serde_json::to_value(&source.source).unwrap();
                assert_eq!(descriptor["rawRD"], serde_json::json!(rd));
                let mutation_json = serde_json::json!({"pageIndex":0,"stableKey":"projection","annotationId":format!("{}R{}",id.0,id.1),"text":"AV office ffi שלום العربية\nSecond line", "rect":rect,"rotation":if rd[0] > 50.0 {0} else {90},"fontSize":18,"color":[17,24,39]});
                let request_json = serde_json::json!({"page":{"view":[0,0,200,100],"rotation":page_rotation,"userUnit":2},"textBoxes":[{"textBox":mutation_json,"source":descriptor}]});
                let request = parse_text_box_appearance_request(&serde_json::to_vec(&request_json).unwrap()).unwrap();
                let projection = build_text_box_appearance_pdf(request).unwrap();
                let second = build_text_box_appearance_pdf(parse_text_box_appearance_request(&serde_json::to_vec(&request_json).unwrap()).unwrap()).unwrap();
                assert_eq!(projection.data, second.data, "immutable inputs produce immutable bytes");
                let saved = recovery_save(document, &NativeMutationsFile {text_boxes: vec![serde_json::from_value(mutation_json.clone()).unwrap()], ..Default::default()}, append);
                let projected = Document::load_mem(&projection.data).unwrap();
                let entry = &projection.metadata.text_boxes[0];
                let projected_id = parse_pdf_object_ref(&entry.annotation_id).unwrap();
                let ap = |doc: &Document, id| {
                    let annotation = doc.get_dictionary(id).unwrap();
                    doc.resolved(doc.resolved(annotation.get(b"AP").unwrap()).unwrap().as_dict().unwrap().get(b"N").unwrap()).unwrap().as_stream().unwrap().clone()
                };
                let actual = ap(&projected, projected_id);
                let expected = ap(&saved, id);
                assert_eq!(actual.content, expected.content, "page rotation {page_rotation}, append {append}, RD {rd:?}");
                for key in [b"BBox".as_slice(), b"Matrix"] { assert_eq!(actual.dict.get(key).unwrap(), expected.dict.get(key).unwrap()); }
                let reopened = collect_parsed_annotations(&saved, "").unwrap();
                let PdfAnnotationParseEntry::TextBox(reopened) = &reopened[0] else { panic!("{:?}", reopened[0]) };
                assert_eq!(entry.fitted_font_size, reopened.font_size);
                let programs = |doc: &Document| {
                    let mut programs = doc.objects.values().filter_map(|o| o.as_dict().ok()?.get(b"FontFile2").ok()?.as_reference().ok())
                        .map(|id| doc.get_object(id).unwrap().as_stream().unwrap().content.clone()).collect::<Vec<_>>();
                    programs.sort(); programs
                };
                assert_eq!(programs(&projected), programs(&saved));
                let mut exact = mutation_json.clone();
                exact["fontSize"] = serde_json::json!(reopened.font_size);
                exact["originalAppearance"] = serde_json::json!({"recoveryData":reopened.recovery_data});
                let exact = serde_json::json!({"page":{"view":[0,0,200,100],"rotation":page_rotation,"userUnit":2},"textBoxes":[{"textBox":exact}]});
                let exact = build_text_box_appearance_pdf(parse_text_box_appearance_request(&serde_json::to_vec(&exact).unwrap()).unwrap()).unwrap();
                let exact_document = Document::load_mem(&exact.data).unwrap();
                let exact_id = parse_pdf_object_ref(&exact.metadata.text_boxes[0].annotation_id).unwrap();
                assert_eq!(ap(&exact_document, exact_id).content, expected.content, "current committed AP is reused byte-for-byte");
                assert_eq!(programs(&exact_document), programs(&saved));
                assert_eq!(exact.metadata.text_boxes[0].line_count, None);
                assert_eq!(exact.metadata.text_boxes[0].text_bounds, None);
            }
        }
    }
}

#[test]
fn appearance_projection_shares_font_subsets_and_preserves_fit_normalization() {
    let json = serde_json::json!({"page":{"view":[0,0,200,100],"rotation":0,"userUnit":1},"textBoxes":[
        {"textBox":{"pageIndex":0,"stableKey":"a","text":"Small AV office", "rect":[10,10,35,30],"rotation":0,"fontSize":18,"color":[0,0,0]}},
        {"textBox":{"pageIndex":0,"stableKey":"b","text":"Other Latin", "rect":[40,10,190,60],"rotation":0,"fontSize":18,"color":[0,0,0]}}
    ]});
    let bytes = serde_json::to_vec(&json).unwrap();
    let projected = build_text_box_appearance_pdf(parse_text_box_appearance_request(&bytes).unwrap()).unwrap();
    assert!(projected.metadata.text_boxes[0].fitted_font_size < 18.0);
    let document = Document::load_mem(&projected.data).unwrap();
    assert_eq!(document.objects.values().filter(|o| o.as_dict().is_ok_and(|dict| dict.has(b"FontFile2"))).count(), 1);
    let mut normalized = json;
    for (input, fitted) in normalized["textBoxes"].as_array_mut().unwrap().iter_mut().zip(projected.metadata.text_boxes) {
        input["textBox"]["fontSize"] = serde_json::json!(fitted.fitted_font_size);
    }
    let normalized = build_text_box_appearance_pdf(parse_text_box_appearance_request(&serde_json::to_vec(&normalized).unwrap()).unwrap()).unwrap();
    assert_eq!(projected.data, normalized.data);
}

/// Two 200 by 100 pages; returns the document and both page ids.
fn two_page_document() -> (Document, ObjectId, ObjectId) {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page = |document: &mut Document| {
        document.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        })
    };
    let first = page(&mut document);
    let second = page(&mut document);
    document.set_object(
        pages_id,
        dictionary! {"Type" => "Pages", "Kids" => vec![first.into(), second.into()], "Count" => 2},
    );
    let catalog = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog);
    (document, first, second)
}

fn set_annots(document: &mut Document, page: ObjectId, annots: &[ObjectId]) {
    let annots: Vec<Object> = annots.iter().map(|id| Object::Reference(*id)).collect();
    document
        .get_dictionary_mut(page)
        .unwrap()
        .set("Annots", annots);
}

fn saved_bytes(document: &mut Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn a_foreign_label_moved_and_edited_in_one_save_keeps_its_frame_rule() {
    // Its appearance draws text only, so its /C is no fill and an edit drops
    // it, as the eager reader decided; read by index, the appearance sits on
    // the page the label leaves.
    let (mut document, first, second) = two_page_document();
    let appearance = document.add_object(Stream::new(
        dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 140.into(), 50.into()]},
        b"BT /Helv 12 Tf 2 2 Td (label) Tj ET".to_vec(),
    ));
    let label = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "P" => first,
        "Rect" => vec![20.into(), 30.into(), 160.into(), 80.into()],
        "NM" => Object::string_literal("moved-label"),
        "Contents" => Object::string_literal("label"),
        "DA" => Object::string_literal("/Helv 12 Tf 0.2 0.3 0.4 rg"),
        "C" => vec![0.2.into(), 0.3.into(), 0.4.into()],
        "AP" => dictionary! {"N" => appearance},
    });
    set_annots(&mut document, first, &[label]);
    let input = saved_bytes(&mut document);
    let mutations = read_native_mutations_bytes(
        serde_json::json!({
            "geometryUpdates": [{"objectNumber": label.0, "generationNumber": label.1, "pageIndex": 1,
                "markerRect": {"left": 0.1, "top": 0.2, "width": 0.7, "height": 0.5}}],
            "textBoxes": [{"pageIndex": 1, "annotationId": format!("{} {} R", label.0, label.1),
                "stableKey": "moved-label", "text": "moved", "rect": [20, 30, 160, 80],
                "rotation": 0, "fontSize": 12, "color": [17, 24, 39]}],
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let saved = append_native_mutations_to_bytes(&input, &mutations, "D:20261123000000Z").unwrap();
    let saved = Document::load_mem(&saved.data).unwrap();
    assert!(!get_page_annots(&saved, first)
        .unwrap()
        .contains(&Object::Reference(label)));
    assert!(get_page_annots(&saved, second)
        .unwrap()
        .contains(&Object::Reference(label)));
    assert!(saved.get_dictionary(label).unwrap().get(b"C").is_err());
}

#[test]
fn a_note_with_a_rollover_appearance_parses_as_a_note() {
    let (mut document, page) = create_test_document();
    let form = |document: &mut Document, content: &[u8]| {
        document.add_object(Stream::new(
            dictionary! {"Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()]},
            content.to_vec(),
        ))
    };
    let normal = form(&mut document, b"0 0 1 rg 0 0 20 20 re f");
    let rollover = form(&mut document, b"1 0 0 rg 0 0 20 20 re f");
    let note = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "P" => page,
        "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
        "NM" => Object::string_literal("rollover-note"),
        "Contents" => Object::string_literal("a note"),
        "AP" => dictionary! {"N" => normal, "R" => rollover},
    });
    set_annots(&mut document, page, &[note]);
    let bytes = saved_bytes(&mut document);
    let parsed = annotation_parse_from_source(&bytes[..], bytes.len() as u64, 1 << 20).unwrap();
    let parsed = String::from_utf8(parsed).unwrap();
    assert!(parsed.contains(r#""kind":"note""#), "{parsed}");
    assert!(!parsed.contains(r#""kind":"foreign""#), "{parsed}");
}

#[test]
fn a_save_report_scope_holds_the_parent_of_each_reply_it_holds() {
    // An edit on the second page re-reads it, and its foreign reply lists
    // under a note on the first page, which the scope must then hold too.
    let (mut document, first, second) = two_page_document();
    let note = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "P" => first,
        "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
        "NM" => Object::string_literal("parent-note"),
        "Contents" => Object::string_literal("parent"),
    });
    let reply = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "P" => second, "IRT" => note,
        "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
        "Contents" => 123,
    });
    set_annots(&mut document, first, &[note]);
    set_annots(&mut document, second, &[reply]);
    let input_path = temp_pdf_path("report-scope-input");
    let output_path = temp_pdf_path("report-scope-output");
    let report_path = temp_pdf_path("report-scope-report");
    let _cleanup = RemovePdfFilesOnDrop([input_path.clone(), output_path.clone()]);
    let bytes = saved_bytes(&mut document);
    write(&input_path, &bytes).unwrap();
    write(&output_path, &bytes).unwrap();
    let mutations = read_native_mutations_bytes(
        br##"{"shapes":{"totalPages":2,"shapes":[{"type":"rectangle","pageIndex":1,"x":0.5,"y":0.2,"width":0.2,"height":0.1,"color":"#336699","opacity":1,"strokeWidth":2,"stableKey":"evb-shape:scope"}]}}"##,
    )
    .unwrap();
    append_native_mutations_path(
        &input_path,
        &output_path,
        &mutations,
        "D:20261123000000Z",
        Some(&report_path),
    )
    .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&read(&report_path).unwrap()).unwrap();
    let _ = remove_file(&report_path);
    assert_eq!(
        report["annotationDeleteEffects"]["affectedPageIndices"],
        serde_json::json!([0, 1])
    );
}

#[test]
fn a_delete_leaves_a_page_dictionary_outside_the_page_tree_alone() {
    // A custom catalog key keeps an orphan /Page reachable; it is not part of
    // the document, so a delete does not rewrite its /Annots.
    let (mut document, page) = create_test_document();
    let note = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "P" => page,
        "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
        "NM" => Object::string_literal("kept-by-orphan"),
        "Contents" => Object::string_literal("note"),
    });
    set_annots(&mut document, page, &[note]);
    let orphan = document.add_object(dictionary! {
        "Type" => "Page",
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Annots" => vec![Object::Reference(note)],
    });
    let root = document.trailer.get(b"Root").unwrap().as_reference().unwrap();
    document
        .get_dictionary_mut(root)
        .unwrap()
        .set("EVBKeep", Object::Reference(orphan));
    let input = saved_bytes(&mut document);
    let mutations = read_native_mutations_bytes(
        serde_json::json!({"deletes": [{"pageIndex": 0, "objectNumber": note.0, "generationNumber": note.1}]})
            .to_string()
            .as_bytes(),
    )
    .unwrap();
    let saved = append_native_mutations_to_bytes(&input, &mutations, "D:20261123000000Z").unwrap();
    let saved = Document::load_mem(&saved.data).unwrap();
    assert!(!get_page_annots(&saved, page)
        .unwrap()
        .contains(&Object::Reference(note)));
    assert!(get_page_annots(&saved, orphan)
        .unwrap()
        .contains(&Object::Reference(note)));
}

#[test]
fn targeted_and_full_append_match_for_cross_page_and_inline_shared_popup_deletes() {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let page1_id = doc.new_object_id();
    let page2_id = doc.new_object_id();
    let page3_id = doc.new_object_id();

    let shared_popup_id = doc.new_object_id();
    let inline_popup_id = doc.new_object_id();
    let note_a = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "F" => 4, "P" => page1_id,
        "Rect" => vec![20.into(), 20.into(), 40.into(), 40.into()],
        "Contents" => Object::string_literal("Owner A on page 1"),
        "Popup" => shared_popup_id,
    });
    let note_b = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "F" => 4, "P" => page2_id,
        "Rect" => vec![20.into(), 20.into(), 40.into(), 40.into()],
        "Contents" => Object::string_literal("Surviving owner B on page 2"),
        "Popup" => shared_popup_id,
    });
    doc.set_object(
        shared_popup_id,
        dictionary! {
            "Type" => "Annot", "Subtype" => "Popup", "P" => page3_id,
            "Rect" => vec![40.into(), 40.into(), 120.into(), 90.into()],
            "Parent" => note_a,
        },
    );
    let note_c = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "F" => 4, "P" => page1_id,
        "Rect" => vec![60.into(), 20.into(), 80.into(), 40.into()],
        "Contents" => Object::string_literal("Owner C sharing with inline"),
        "Popup" => inline_popup_id,
    });
    doc.set_object(
        inline_popup_id,
        dictionary! {
            "Type" => "Annot", "Subtype" => "Popup", "P" => page3_id,
            "Rect" => vec![40.into(), 100.into(), 120.into(), 150.into()],
            "Parent" => note_c,
        },
    );
    let inline_survivor = Object::Dictionary(dictionary! {
        "Type" => "Annot", "Subtype" => "Text",
        "Rect" => vec![60.into(), 20.into(), 80.into(), 40.into()],
        "Contents" => Object::string_literal("Inline survivor on page 2"),
        "Popup" => inline_popup_id,
    });

    doc.set_object(
        page1_id,
        dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => vec![Object::Reference(note_a), Object::Reference(note_c)],
        },
    );
    doc.set_object(
        page2_id,
        dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => vec![Object::Reference(note_b), inline_survivor],
        },
    );
    doc.set_object(
        page3_id,
        dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Annots" => vec![Object::Reference(shared_popup_id), Object::Reference(inline_popup_id)],
        },
    );
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![
                Object::Reference(page1_id),
                Object::Reference(page2_id),
                Object::Reference(page3_id),
            ],
            "Count" => 3,
        },
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let base_bytes = saved_bytes(&mut doc);

    let delete_both_page1_owners = read_native_mutations_bytes(
        serde_json::json!({
            "deletes": [
                { "pageIndex": 0, "objectNumber": note_a.0, "generationNumber": note_a.1 },
                { "pageIndex": 0, "objectNumber": note_c.0, "generationNumber": note_c.1 }
            ]
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();

    let mut full_source =
        SourcePdf::open_append_base_naming(base_bytes.as_slice(), base_bytes.len() as u64, &[])
            .unwrap();
    let mut full_incremental = full_source.take_append_base().unwrap();
    let mut full_bindings = Vec::new();
    apply_native_mutations_with_bindings(
        &mut full_incremental,
        &delete_both_page1_owners,
        "D:20261202000000Z",
        &mut full_bindings,
    )
    .unwrap();
    let full_revision = build_incremental_revision(&mut full_incremental).unwrap();
    let mut full_bytes = base_bytes.clone();
    full_bytes.extend_from_slice(&full_revision);
    let full_effects = annotation_delete_effects(&full_incremental)
        .unwrap()
        .map(|value| serde_json::to_value(value).unwrap());

    let mut targeted_bytes = base_bytes.clone();
    let targeted = append_native_mutations_to_source(
        base_bytes.as_slice(),
        base_bytes.len() as u64,
        &delete_both_page1_owners,
        "D:20261202000000Z",
        |revision| {
            targeted_bytes.extend_from_slice(revision);
            Ok(revision.to_vec())
        },
    )
    .unwrap();
    assert_pdf_eq(&targeted_bytes, &full_bytes);
    let targeted_effects = targeted
        .annotation_delete_effects
        .as_ref()
        .map(|value| serde_json::to_value(value).unwrap());
    assert_eq!(targeted_effects, full_effects);
    let effects = targeted.annotation_delete_effects.unwrap();
    assert_eq!(effects.affected_page_indices, vec![0, 1, 2]);

    let reloaded = Document::load_mem(&targeted_bytes).unwrap();
    assert_eq!(
        reloaded
            .get_dictionary(shared_popup_id)
            .unwrap()
            .get(b"Parent")
            .unwrap()
            .as_reference()
            .unwrap(),
        note_b
    );
    assert!(
        reloaded
            .get_dictionary(inline_popup_id)
            .unwrap()
            .get(b"Parent")
            .is_err(),
        "inline survivor keeps popup and strips stale /Parent"
    );
}

fn create_versioned_note_test_doc(
    header_version: &str,
    catalog_version: Option<&str>,
) -> (Document, ObjectId) {
    let mut doc = Document::with_version(header_version);
    let catalog_id = doc.new_object_id();
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    let contents_id = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let mut catalog = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    if let Some(version) = catalog_version {
        catalog.set("Version", Object::Name(version.as_bytes().to_vec()));
    }
    doc.set_object(catalog_id, catalog);
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
            "MediaBox" => vec![0.into(), 0.into(), 240.into(), 180.into()],
            "Resources" => dictionary! {},
        },
    );
    doc.set_object(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => contents_id,
        },
    );
    doc.trailer.set("Root", catalog_id);
    (doc, page_id)
}

fn add_legacy_note_marker(
    doc: &mut Document,
    page_id: ObjectId,
    name: &str,
    contents: &str,
    x: f32,
    y: f32,
) -> (ObjectId, ObjectId) {
    let blank_ap = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
            "Resources" => dictionary! {},
        },
        Vec::new(),
    ));
    let marker_id = doc.new_object_id();
    let popup_id = doc.new_object_id();
    let rect = vec![
        Object::Real(x),
        Object::Real(y),
        Object::Real(x + 1.0),
        Object::Real(y + 1.0),
    ];
    doc.set_object(
        marker_id,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "F" => 4,
            "Rect" => rect.clone(),
            "Contents" => text_object(contents),
            "T" => text_object("Legacy author"),
            "NM" => text_object(name),
            "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
            "AP" => dictionary! { "N" => blank_ap },
            "P" => page_id,
            "Popup" => popup_id,
        },
    );
    doc.set_object(
        popup_id,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Popup",
            "F" => 28,
            "Rect" => rect,
            "Contents" => text_object(contents),
            "T" => text_object("Legacy author"),
            "P" => page_id,
            "Parent" => marker_id,
        },
    );
    let mut annots = get_page_annots(doc, page_id).unwrap();
    annots.extend([Object::Reference(marker_id), Object::Reference(popup_id)]);
    doc.get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", annots);
    (marker_id, popup_id)
}

fn assert_note_icon_appearance(doc: &Document, annot_id: ObjectId, expected_fill_op: &str) {
    let dict = doc.get_dictionary(annot_id).unwrap();
    assert_eq!(annotation_subtype(dict), "text");
    assert_eq!(
        dict.get(b"Name").unwrap().as_name().unwrap(),
        b"Note"
    );
    let ap_dict = doc.resolved(dict.get(b"AP").unwrap()).unwrap().as_dict().unwrap();
    let normal_ref = ap_dict.get(b"N").unwrap().as_reference().unwrap();
    let stream = doc.get_object(normal_ref).unwrap().as_stream().unwrap();
    assert_eq!(stream.dict.get(b"Type").unwrap().as_name().unwrap(), b"XObject");
    assert_eq!(stream.dict.get(b"Subtype").unwrap().as_name().unwrap(), b"Form");
    assert_eq!(
        annotation_numbers(doc, stream.dict.get(b"BBox").unwrap()).unwrap(),
        vec![0.0, 0.0, 20.0, 20.0]
    );
    assert!(stream.dict.get(b"Resources").unwrap().as_dict().unwrap().is_empty());
    let content = String::from_utf8(stream.content.clone()).unwrap();
    assert!(
        content.contains(expected_fill_op),
        "expected Note-icon appearance fill `{expected_fill_op}`, got `{content}`"
    );
    let expected = synthesized_note_icon_stream(doc, dict).unwrap();
    assert_eq!(stream.content, expected.content);
    let popup_id = annotation_related_ref(dict, b"Popup").unwrap();
    assert!(
        doc.get_dictionary(popup_id).unwrap().get(b"AP").is_err(),
        "Popup annotation must not carry /AP"
    );
}

#[test]
fn pdf_2_0_new_notes_write_note_icon_appearance_for_header_and_catalog_version() {
    let modified = "D:20261202000000Z";
    for (label, header, catalog_ver) in [
        ("header-only-2.0", "2.0", None),
        ("catalog-only-2.0", "1.7", Some("2.0")),
    ] {
        for (color, expected_fill) in [(None, "1 1 0 rg"), (Some("#ff8000"), "1 0.502 0 rg")] {
            let (mut doc, page_id) = create_versioned_note_test_doc(header, catalog_ver);
            let base_bytes = saved_bytes(&mut doc);
            let note = TextNote {
                recovery_data: None,
                page_index: 0,
                stable_key: "pdf2-note".to_string(),
                text: "New PDF 2.0 note".to_string(),
                text_changed: None,
                marker_rect: MarkerRect {
                    left: 0.1,
                    top: 0.2,
                    width: 0.08,
                    height: 0.1,
                },
                author: Some("Alice".to_string()),
                color: color.map(str::to_string),
                created_at: None,
                open: false,
            };
            let mutations = NativeMutationsFile {
                notes: vec![note],
                ..NativeMutationsFile::default()
            };

            // Incremental append (also runs validate_appended_revision_postconditions_with_page_ids).
            let appended = append_native_mutations_to_bytes(&base_bytes, &mutations, modified)
                .unwrap_or_else(|e| panic!("{label} append failed: {e}"));
            let reloaded = Document::load_mem(&appended.data).unwrap();
            let note_id = get_page_annots(&reloaded, page_id)
                .unwrap()
                .into_iter()
                .filter_map(|o| o.as_reference().ok())
                .find(|id| annotation_subtype(reloaded.get_dictionary(*id).unwrap()) == "text")
                .unwrap();
            assert_note_icon_appearance(&reloaded, note_id, expected_fill);
            let parsed = collect_parsed_annotations(&reloaded, "").unwrap();
            assert!(parsed.iter().any(|entry| matches!(
                entry,
                PdfAnnotationParseEntry::Note(n) if n.contents == "New PDF 2.0 note"
            )));

            // Postcondition must reject a PDF 2.0 Text note missing /AP.
            let mut broken = reloaded.clone();
            broken.get_dictionary_mut(note_id).unwrap().remove(b"AP");
            let err = validate_appended_revision_postconditions(&broken, &mutations, modified)
                .unwrap_err()
                .to_string();
            assert!(err.contains("missing a valid normal AP"), "got: {err}");

            // Full rewrite path.
            let mut full = Document::load_mem(&base_bytes).unwrap();
            apply_native_mutations(&mut full, &mutations, modified).unwrap();
            validate_appended_revision_postconditions(&full, &mutations, modified).unwrap();
            let full_note_id = get_page_annots(&full, page_id)
                .unwrap()
                .into_iter()
                .filter_map(|o| o.as_reference().ok())
                .find(|id| annotation_subtype(full.get_dictionary(*id).unwrap()) == "text")
                .unwrap();
            assert_note_icon_appearance(&full, full_note_id, expected_fill);
        }
    }
}

fn non_xref_object_count(doc: &Document) -> usize {
    doc.objects
        .values()
        .filter(|object| object.type_name().ok() != Some(b"XRef"))
        .count()
}

fn minimal_classic_xref_pdf(header_version: &str) -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(format!("%PDF-{header_version}\n").as_bytes());
    pdf.extend_from_slice(b"%\xFF\xFF\xFF\xFF\n");
    let off1 = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R  >>\nendobj\n");
    let off2 = pdf.len();
    pdf.extend_from_slice(
        b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] /MediaBox [0 0 240 180] /Resources << >>  >>\nendobj\n",
    );
    let off3 = pdf.len();
    pdf.extend_from_slice(b"3 0 obj\n<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots []  >>\nendobj\n");
    let off4 = pdf.len();
    pdf.extend_from_slice(b"4 0 obj\n<< /Length 0  >>\nstream\n\nendstream\nendobj\n");
    let xref_off = pdf.len();
    pdf.extend_from_slice(
        format!(
            "xref\n0 5\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \n{off4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
        )
        .as_bytes(),
    );
    pdf
}

#[test]
fn pdf_1_7_note_append_is_byte_identical_and_omits_ap() {
    let modified = "D:20261202000000Z";
    // 1. Exact byte-for-byte identity on a classic-xref %PDF-1.7 control matching
    //    the pre-L-53 incremental append layout (zero /AP, zero extra object IDs).
    let classic_base = minimal_classic_xref_pdf("1.7");
    assert_eq!(classic_base.len(), 452);
    let classic_mutations = NativeMutationsFile {
        notes: vec![TextNote {
            recovery_data: None,
            page_index: 0,
            stable_key: "pdf2-note".to_string(),
            text: "New PDF 2.0 note".to_string(),
            text_changed: None,
            marker_rect: MarkerRect {
                left: 0.1,
                top: 0.2,
                width: 0.08,
                height: 0.1,
            },
            author: None,
            color: None,
            created_at: None,
            open: false,
        }],
        ..NativeMutationsFile::default()
    };
    let classic_appended =
        append_native_mutations_to_bytes(&classic_base, &classic_mutations, modified).unwrap();
    let expected_pre_l53_revision = concat!(
        "3 0 obj\n<</Type/Page/Parent 2 0 R/Contents 4 0 R/Annots[5 0 R 6 0 R]>>\nendobj\n",
        "5 0 obj\n<</Type/Annot/Subtype/Text/Name/Note/F 4/Rect[23.6 125 43.6 145]/Contents<FEFF004E00650077002000500044004600200032002E00300020006E006F00740065>/T<FEFF>/M(D:20261202000000Z)/CreationDate(D:20261202000000Z)/NM<FEFF0070006400660032002D006E006F00740065>/Open false/P 3 0 R/Popup 6 0 R>>\nendobj\n",
        "6 0 obj\n<</Type/Annot/Subtype/Popup/F 28/Parent 5 0 R/Rect[23.6 125 43.6 145]/Contents<FEFF004E00650077002000500044004600200032002E00300020006E006F00740065>/M(D:20261202000000Z)/T<FEFF>/P 3 0 R>>\nendobj\n",
        "xref\n3 1\n0000000452 00000 n \n5 2\n0000000530 00000 n \n0000000828 00000 n \n",
        "trailer\n<</Root 1 0 R/Prev 289/ID[<00000000000000000000000000000000><00000000000000000000000000000000>]/Size 7>>\nstartxref\n1031\n%%EOF"
    );
    let (id0, id1) =
        assert_hex_trailer_id_pair(&Document::load_mem(&classic_appended.data).unwrap());
    assert_eq!(id0, id1);
    assert_eq!(
        std::str::from_utf8(&mask_trailer_ids(&classic_appended.data[classic_base.len()..]))
            .unwrap(),
        expected_pre_l53_revision,
        "PDF 1.7 classic-xref append must match pre-L-53 layout aside from minted /ID"
    );

    // 2. Xref-stream %PDF-1.7 and %PDF-1.4 + catalog /Version /1.7 omit /AP and
    //    allocate only the Text note + Popup (+2 non-XRef objects).
    for (header, catalog_ver) in [("1.7", None), ("1.4", Some("1.7"))] {
        let (mut doc, page_id) = create_versioned_note_test_doc(header, catalog_ver);
        let base_bytes = saved_bytes(&mut doc);
        let base_count = non_xref_object_count(&Document::load_mem(&base_bytes).unwrap());
        let mutations = NativeMutationsFile {
            notes: vec![TextNote {
                recovery_data: None,
                page_index: 0,
                stable_key: "pdf17-note".to_string(),
                text: "PDF 1.7 note".to_string(),
                text_changed: None,
                marker_rect: MarkerRect {
                    left: 0.1,
                    top: 0.2,
                    width: 0.08,
                    height: 0.1,
                },
                author: None,
                color: None,
                created_at: None,
                open: false,
            }],
            ..NativeMutationsFile::default()
        };

        let appended = append_native_mutations_to_bytes(&base_bytes, &mutations, modified).unwrap();
        let revision = &appended.data[base_bytes.len()..];
        assert!(
            !String::from_utf8_lossy(revision).contains("/AP"),
            "pre-2.0 append must not write /AP: {}",
            String::from_utf8_lossy(revision)
        );
        let reloaded = Document::load_mem(&appended.data).unwrap();
        assert_eq!(non_xref_object_count(&reloaded), base_count + 2);
        let note_id = get_page_annots(&reloaded, page_id)
            .unwrap()
            .into_iter()
            .filter_map(|o| o.as_reference().ok())
            .find(|id| annotation_subtype(reloaded.get_dictionary(*id).unwrap()) == "text")
            .unwrap();
        assert!(reloaded.get_dictionary(note_id).unwrap().get(b"AP").is_err());

        let second = append_native_mutations_to_bytes(&base_bytes, &mutations, modified).unwrap();
        assert_pdf_eq(&appended.data, &second.data);
    }

    // 3. Legacy marker conversion on PDF 1.7 must allocate no AP object.
    let (mut doc, page_id) = create_versioned_note_test_doc("1.7", None);
    let (marker_id, _) = add_legacy_note_marker(&mut doc, page_id, "legacy-17", "old", 40.0, 50.0);
    let base_bytes = saved_bytes(&mut doc);
    let base_count = non_xref_object_count(&Document::load_mem(&base_bytes).unwrap());
    let mutations = NativeMutationsFile {
        updates: vec![NoteTextUpdate {
            object_number: marker_id.0,
            generation_number: marker_id.1,
            text: "converted on 1.7".to_string(),
            text_changed: None,
        }],
        ..NativeMutationsFile::default()
    };
    let appended = append_native_mutations_to_bytes(&base_bytes, &mutations, modified).unwrap();
    let reloaded = Document::load_mem(&appended.data).unwrap();
    assert_eq!(non_xref_object_count(&reloaded), base_count);
    assert_eq!(
        annotation_subtype(reloaded.get_dictionary(marker_id).unwrap()),
        "text"
    );
    assert!(reloaded.get_dictionary(marker_id).unwrap().get(b"AP").is_err());
}

#[test]
fn a_recoloured_note_gets_a_picture_in_its_new_colour() {
    for version in ["1.7", "2.0"] {
        let (mut doc, page_id) = create_versioned_note_test_doc(version, None);
        let picture = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 16.into(), 16.into()],
            },
            b"q 1 0.82 0 rg 0 0 16 16 re f Q\n".to_vec(),
        ));
        let note_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Name" => "Comment",
            "F" => 4,
            "Rect" => vec![20.into(), 120.into(), 40.into(), 140.into()],
            "C" => vec![1.into(), Object::Real(0.8196), 0.into()],
            "Contents" => text_object("From another program"),
            "NM" => text_object("foreign-note"),
            "AP" => dictionary! { "N" => picture },
            "P" => page_id,
        });
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(note_id)]);
        let bytes = saved_bytes(&mut doc);
        // The picture's object and its drawing after the note is moved in `color`.
        let moved = |color: &str| {
            let update = NativeMutationsFile {
                geometry_updates: vec![NoteGeometryUpdate {
                    object_number: note_id.0,
                    generation_number: note_id.1,
                    page_index: 0,
                    marker_rect: MarkerRect {
                        left: 0.4,
                        top: 0.3,
                        width: 0.08,
                        height: 0.1,
                    },
                    color: Some(Some(color.to_string())),
                    open: Some(false),
                }],
                ..NativeMutationsFile::default()
            };
            let saved =
                append_native_mutations_to_bytes(&bytes, &update, "D:20261225000000Z").unwrap();
            let saved = Document::load_mem(&saved.data).unwrap();
            let shown = saved
                .get_dictionary(note_id)
                .unwrap()
                .get(b"AP")
                .and_then(Object::as_dict)
                .and_then(|states| states.get(b"N"))
                .and_then(Object::as_reference)
                .unwrap();
            let drawing = &saved
                .get_object(shown)
                .unwrap()
                .as_stream()
                .unwrap()
                .content;
            (shown, String::from_utf8_lossy(drawing).into_owned())
        };
        assert_eq!(
            moved("#ffd100").0,
            picture,
            "PDF {version}: the same colour"
        );
        let (shown, drawing) = moved("#00ff00");
        assert_ne!(shown, picture, "PDF {version}: another colour");
        assert!(drawing.contains("0 1 0 rg"), "{drawing}");
    }
}

#[test]
fn pdf_2_0_preserves_imported_text_note_ap_on_text_geometry_and_recovery() {
    let modified = "D:20261202000000Z";
    let (mut doc, page_id) = create_versioned_note_test_doc("2.0", None);
    let custom_ap_content = b"q 0 0 1 rg 0 0 16 16 re f Q\n".to_vec();
    let custom_ap_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 16.into(), 16.into()],
            "Resources" => dictionary! {},
        },
        custom_ap_content.clone(),
    ));
    let note_id = doc.new_object_id();
    let popup_id = doc.new_object_id();
    let rect = vec![20.into(), 120.into(), 40.into(), 140.into()];
    doc.set_object(
        note_id,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Name" => "Comment",
            "F" => 4,
            "Rect" => rect.clone(),
            "Contents" => text_object("Imported PDF 2.0 note"),
            "T" => text_object("Producer"),
            "NM" => text_object("imported-ap-note"),
            "AP" => dictionary! { "N" => custom_ap_id },
            "P" => page_id,
            "Popup" => popup_id,
        },
    );
    doc.set_object(
        popup_id,
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Popup",
            "F" => 28,
            "Rect" => rect,
            "Contents" => text_object("Imported PDF 2.0 note"),
            "T" => text_object("Producer"),
            "P" => page_id,
            "Parent" => note_id,
        },
    );
    doc.get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(note_id), Object::Reference(popup_id)]);
    let base_bytes = saved_bytes(&mut doc);
    let base_count = non_xref_object_count(&Document::load_mem(&base_bytes).unwrap());

    // 1. Text-only edit preserves producer /AP reference and allocates no object.
    let text_edit = NativeMutationsFile {
        updates: vec![NoteTextUpdate {
            object_number: note_id.0,
            generation_number: note_id.1,
            text: "Edited text".to_string(),
            text_changed: None,
        }],
        ..NativeMutationsFile::default()
    };
    let after_text = append_native_mutations_to_bytes(&base_bytes, &text_edit, modified).unwrap();
    let reloaded_text = Document::load_mem(&after_text.data).unwrap();
    assert_eq!(non_xref_object_count(&reloaded_text), base_count);
    let ap_ref = reloaded_text
        .get_dictionary(note_id)
        .unwrap()
        .get(b"AP")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"N")
        .unwrap()
        .as_reference()
        .unwrap();
    assert_eq!(ap_ref, custom_ap_id);
    assert_eq!(
        reloaded_text
            .get_object(ap_ref)
            .unwrap()
            .as_stream()
            .unwrap()
            .content,
        custom_ap_content
    );

    // 2. Geometry edit on imported /Text preserves producer /AP reference.
    let geom_edit = NativeMutationsFile {
        geometry_updates: vec![NoteGeometryUpdate {
            object_number: note_id.0,
            generation_number: note_id.1,
            page_index: 0,
            marker_rect: MarkerRect {
                left: 0.4,
                top: 0.3,
                width: 0.08,
                height: 0.1,
            },
            color: Some(None),
            open: Some(true),
        }],
        ..NativeMutationsFile::default()
    };
    let after_geom =
        append_native_mutations_to_bytes(&after_text.data, &geom_edit, modified).unwrap();
    let reloaded_geom = Document::load_mem(&after_geom.data).unwrap();
    assert_eq!(non_xref_object_count(&reloaded_geom), base_count);
    let geom_ap_ref = reloaded_geom
        .get_dictionary(note_id)
        .unwrap()
        .get(b"AP")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"N")
        .unwrap()
        .as_reference()
        .unwrap();
    assert_eq!(geom_ap_ref, custom_ap_id);

    // 3. Recovery of deleted imported /Text note preserves producer /AP stream.
    let parsed = collect_parsed_annotations(&reloaded_geom, "").unwrap();
    let saved_note = parsed
        .into_iter()
        .find_map(|entry| match entry {
            PdfAnnotationParseEntry::Note(value) => Some(value),
            _ => None,
        })
        .unwrap();
    let delete = NativeMutationsFile {
        deletes: vec![AnnotationDelete {
            page_index: 0,
            object_number: Some(note_id.0),
            generation_number: Some(note_id.1),
            stable_key: None,
            created_at: None,
        }],
        ..NativeMutationsFile::default()
    };
    let after_delete =
        append_native_mutations_to_bytes(&after_geom.data, &delete, modified).unwrap();
    let restore = NativeMutationsFile {
        notes: vec![TextNote {
            recovery_data: saved_note.recovery_data,
            page_index: 0,
            stable_key: "imported-ap-note".to_string(),
            text: "Restored text".to_string(),
            text_changed: None,
            marker_rect: MarkerRect {
                left: 0.4,
                top: 0.3,
                width: 0.08,
                height: 0.1,
            },
            author: Some("Producer".to_string()),
            color: None,
            created_at: None,
            open: false,
        }],
        ..NativeMutationsFile::default()
    };
    let after_restore =
        append_native_mutations_to_bytes(&after_delete.data, &restore, modified).unwrap();
    let reloaded_restore = Document::load_mem(&after_restore.data).unwrap();
    let restored_id = get_page_annots(&reloaded_restore, page_id)
        .unwrap()
        .into_iter()
        .filter_map(|o| o.as_reference().ok())
        .find(|id| annotation_subtype(reloaded_restore.get_dictionary(*id).unwrap()) == "text")
        .unwrap();
    let restored_ap_ref = reloaded_restore
        .get_dictionary(restored_id)
        .unwrap()
        .get(b"AP")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"N")
        .unwrap()
        .as_reference()
        .unwrap();
    assert_eq!(
        reloaded_restore
            .get_object(restored_ap_ref)
            .unwrap()
            .as_stream()
            .unwrap()
            .content,
        custom_ap_content,
        "recovered PDF 2.0 /Text note must preserve producer /AP"
    );
}

#[test]
fn pdf_2_0_converted_legacy_markers_get_note_icon_ap_while_untouched_marker_stays_unchanged() {
    let modified = "D:20261202000000Z";
    for (header, catalog_ver) in [("2.0", None), ("1.7", Some("2.0"))] {
        // 1. Text-only edit converts targeted marker and leaves sibling marker untouched.
        let (mut doc, page_id) = create_versioned_note_test_doc(header, catalog_ver);
        let (marker_a, _) = add_legacy_note_marker(&mut doc, page_id, "marker-a", "A", 40.0, 50.0);
        let (marker_b, _) = add_legacy_note_marker(&mut doc, page_id, "marker-b", "B", 120.0, 50.0);
        let base_bytes = saved_bytes(&mut doc);
        let edit_a = NativeMutationsFile {
            updates: vec![NoteTextUpdate {
                object_number: marker_a.0,
                generation_number: marker_a.1,
                text: "A updated".to_string(),
                text_changed: None,
            }],
            ..NativeMutationsFile::default()
        };
        let after_text = append_native_mutations_to_bytes(&base_bytes, &edit_a, modified).unwrap();
        let reloaded = Document::load_mem(&after_text.data).unwrap();
        assert_note_icon_appearance(&reloaded, marker_a, "1 1 0 rg");
        let untouched = reloaded.get_dictionary(marker_b).unwrap();
        assert_eq!(annotation_subtype(untouched), "freetext");
        let untouched_ap_ref = untouched
            .get(b"AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"N")
            .unwrap()
            .as_reference()
            .unwrap();
        assert!(
            reloaded
                .get_object(untouched_ap_ref)
                .unwrap()
                .as_stream()
                .unwrap()
                .content
                .is_empty(),
            "untouched legacy marker must retain its original blank AP"
        );

        // 2. Geometry + color edit on the remaining legacy marker converts it with updated fill.
        let edit_b = NativeMutationsFile {
            geometry_updates: vec![NoteGeometryUpdate {
                object_number: marker_b.0,
                generation_number: marker_b.1,
                page_index: 0,
                marker_rect: MarkerRect {
                    left: 0.5,
                    top: 0.4,
                    width: 0.08,
                    height: 0.1,
                },
                color: Some(Some("#00aa55".to_string())),
                open: Some(false),
            }],
            ..NativeMutationsFile::default()
        };
        let after_geom =
            append_native_mutations_to_bytes(&after_text.data, &edit_b, modified).unwrap();
        let reloaded_geom = Document::load_mem(&after_geom.data).unwrap();
        assert_note_icon_appearance(&reloaded_geom, marker_b, "0 0.6667 0.3333 rg");

        // 3. Stable-name upsert converts a legacy marker and is idempotent on replay.
        let (mut upsert_doc, upsert_page) = create_versioned_note_test_doc(header, catalog_ver);
        let (upsert_marker, _) =
            add_legacy_note_marker(&mut upsert_doc, upsert_page, "stable-marker", "old", 60.0, 80.0);
        let upsert_base = saved_bytes(&mut upsert_doc);
        let upsert = NativeMutationsFile {
            notes: vec![TextNote {
                recovery_data: None,
                page_index: 0,
                stable_key: "stable-marker".to_string(),
                text: "upserted".to_string(),
                text_changed: None,
                marker_rect: MarkerRect {
                    left: 0.25,
                    top: 0.35,
                    width: 0.08,
                    height: 0.1,
                },
                author: Some("Alice".to_string()),
                color: None,
                created_at: None,
                open: false,
            }],
            ..NativeMutationsFile::default()
        };
        let after_upsert = append_native_mutations_to_bytes(&upsert_base, &upsert, modified).unwrap();
        let reloaded_upsert = Document::load_mem(&after_upsert.data).unwrap();
        assert_note_icon_appearance(&reloaded_upsert, upsert_marker, "1 1 0 rg");
        let count_after_first = non_xref_object_count(&reloaded_upsert);
        let ap_ref_after_first = reloaded_upsert
            .get_dictionary(upsert_marker)
            .unwrap()
            .get(b"AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"N")
            .unwrap()
            .as_reference()
            .unwrap();
        let after_replay =
            append_native_mutations_to_bytes(&after_upsert.data, &upsert, modified).unwrap();
        let reloaded_replay = Document::load_mem(&after_replay.data).unwrap();
        assert_eq!(
            non_xref_object_count(&reloaded_replay),
            count_after_first,
            "replaying stable-name upsert must reuse valid existing AP without extra allocation"
        );
        assert_eq!(
            reloaded_replay
                .get_dictionary(upsert_marker)
                .unwrap()
                .get(b"AP")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"N")
                .unwrap()
                .as_reference()
                .unwrap(),
            ap_ref_after_first
        );
        assert_note_icon_appearance(&reloaded_replay, upsert_marker, "1 1 0 rg");

        // 4. Recovered legacy marker converts to /Text and receives Note-icon /AP /N.
        let (mut rec_doc, rec_page) = create_versioned_note_test_doc(header, catalog_ver);
        let (rec_marker, _) =
            add_legacy_note_marker(&mut rec_doc, rec_page, "rec-marker", "recover me", 70.0, 90.0);
        let rec_base = saved_bytes(&mut rec_doc);
        let rec_loaded = Document::load_mem(&rec_base).unwrap();
        let parsed = collect_parsed_annotations(&rec_loaded, "").unwrap();
        let saved_legacy = parsed
            .into_iter()
            .find_map(|entry| match entry {
                PdfAnnotationParseEntry::Note(value) => Some(value),
                _ => None,
            })
            .unwrap();
        let del_legacy = NativeMutationsFile {
            deletes: vec![AnnotationDelete {
                page_index: 0,
                object_number: Some(rec_marker.0),
                generation_number: Some(rec_marker.1),
                stable_key: None,
                created_at: None,
            }],
            ..NativeMutationsFile::default()
        };
        let after_del = append_native_mutations_to_bytes(&rec_base, &del_legacy, modified).unwrap();
        let restore_legacy = NativeMutationsFile {
            notes: vec![TextNote {
                recovery_data: saved_legacy.recovery_data,
                page_index: 0,
                stable_key: "rec-marker".to_string(),
                text: "recovered marker".to_string(),
                text_changed: None,
                marker_rect: MarkerRect {
                    left: 0.3,
                    top: 0.4,
                    width: 0.08,
                    height: 0.1,
                },
                author: Some("Legacy author".to_string()),
                color: None,
                created_at: None,
                open: false,
            }],
            ..NativeMutationsFile::default()
        };
        let after_rec =
            append_native_mutations_to_bytes(&after_del.data, &restore_legacy, modified).unwrap();
        let reloaded_rec = Document::load_mem(&after_rec.data).unwrap();
        let restored_id = get_page_annots(&reloaded_rec, rec_page)
            .unwrap()
            .into_iter()
            .filter_map(|o| o.as_reference().ok())
            .find(|id| annotation_subtype(reloaded_rec.get_dictionary(*id).unwrap()) == "text")
            .unwrap();
        assert_note_icon_appearance(&reloaded_rec, restored_id, "1 1 0 rg");
    }
}

#[test]
fn pdf_rect_to_marker_rect_snaps_f32_edge_overshoot_on_exact_f64_a4_page_view() {
    let a4_view = PdfRect {
        x1: 0.0,
        y1: 0.0,
        x2: 595.28,
        y2: 841.89,
    };
    let f32_right_top = PdfRect {
        x1: 535.752_f32 as f64,
        y1: 650.0,
        x2: 595.28_f32 as f64,
        y2: 841.89_f32 as f64,
    };
    assert!(f32_right_top.x2 > a4_view.x2);
    assert!(f32_right_top.y2 > a4_view.y2);

    for rotation in [0, 90, 180, 270] {
        let marker = pdf_rect_to_marker_rect(f32_right_top, a4_view, rotation).unwrap();
        assert!(marker.left >= 0.0 && marker.top >= 0.0);
        assert!(marker.left + marker.width <= 1.0);
        assert!(marker.top + marker.height <= 1.0);
    }

    let genuinely_outside = PdfRect {
        x1: 535.752,
        y1: 650.0,
        x2: 595.29,
        y2: 841.89,
    };
    assert!(pdf_rect_to_marker_rect(genuinely_outside, a4_view, 0).is_err());

    let high_precision_view = PdfRect {
        x1: 12_345_678.01,
        y1: 0.0,
        x2: 12_345_678.26,
        y2: 100.0,
    };
    let outside_high_precision = PdfRect {
        x1: 12_345_678.01,
        y1: 10.0,
        x2: 12_345_678.30,
        y2: 50.0,
    };
    assert!(pdf_rect_to_marker_rect(outside_high_precision, high_precision_view, 0).is_err());
}

#[test]
fn evb_affine_copy_keeps_editable_geometry_and_appearance_through_save() {
    use crate::split_pages::{transform_annotation_geometry, PdfMatrix};

    let linear = |angle: f64, sx: f64, sy: f64| {
        let (s, c) = angle.to_radians().sin_cos();
        [sx * c, sx * s, -sy * s, sy * c]
    };
    let cases = [
        (linear(1.3, 1., 1.), 0i64, 1.),
        (linear(-4., 1., 1.), 0, 1.),
        (linear(0., 1.001, 1.), 0, 1.001f64.sqrt()),
        (linear(0., 1.03, 1.), 0, 1.03f64.sqrt()),
        (linear(92., 1.03, 0.97), 90, (1.03f64 * 0.97).sqrt()),
        // Polar rotation is nearest 0 even though the first column is >45 degrees.
        ([1., 2., 0., 4.], 0, 2.),
        ([0., 1., -1., 0.], 90, 1.),
    ];
    for page_rotation in [0, 90] {
        for rotation in [0u16, 90] {
            for (linear, quarter, unit_scale) in cases {
                let (mut doc, page_id) = create_test_document();
                let page = doc.get_dictionary_mut(page_id).unwrap();
                page.set("MediaBox", vec![0.into(), 0.into(), 800.into(), 800.into()]);
                page.set("CropBox", vec![0.into(), 0.into(), 800.into(), 800.into()]);
                page.set("Rotate", page_rotation);
                let make_editor =
                    |annotation_id: Option<String>,
                     text: String,
                     rect: [f64; 4],
                     rotation: u16,
                     font_size: f64| TextBoxMutation {
                        source: None,
                        original_appearance: None,
                        page_rotation: None,
                        page_index: 0,
                        stable_key: "affine-box".into(),
                        annotation_id,
                        text,
                        rect,
                        rotation,
                        font_size,
                        color: [0, 0, 0],
                        author: None,
                        created_at: None,
                        modified_at: None,
                        text_changed: None,
                    };
                apply_native_mutations(
                    &mut doc,
                    &NativeMutationsFile {
                        text_boxes: vec![make_editor(
                            None,
                            "Label".into(),
                            [60., 80., 140., 120.],
                            rotation,
                            10.,
                        )],
                        ..Default::default()
                    },
                    "D:20261010000000Z",
                )
                .unwrap();
                let id = get_page_annots(&doc, page_id).unwrap()[0]
                    .as_reference()
                    .unwrap();
                let get_normal = |annotation: &Dictionary| {
                    annotation
                        .get(b"AP")
                        .unwrap()
                        .as_dict()
                        .unwrap()
                        .get(b"N")
                        .unwrap()
                        .clone()
                };

                // Transform, serialize, parse and edit the same object twice.
                for step in 0..2 {
                    let mut annotation = doc.get_dictionary(id).unwrap().clone();
                    let old = parse_rect(annotation.get(b"Rect").unwrap()).unwrap();
                    let old_center = ((old.x1 + old.x2) / 2., (old.y1 + old.y2) / 2.);
                    let [a, b, c, d] = linear;
                    let target = (300. + f64::from(step) * 20., 350. + f64::from(step) * 10.);
                    let matrix = [
                        a,
                        b,
                        c,
                        d,
                        target.0 - a * old_center.0 - c * old_center.1,
                        target.1 - b * old_center.0 - d * old_center.1,
                    ];
                    let (sa, sb, sc, sd) = if quarter == 90 {
                        (0., unit_scale, -unit_scale, 0.)
                    } else {
                        (unit_scale, 0., 0., unit_scale)
                    };
                    let effective = PdfMatrix::from_values([
                        sa,
                        sb,
                        sc,
                        sd,
                        target.0 - sa * old_center.0 - sc * old_center.1,
                        target.1 - sb * old_center.0 - sd * old_center.1,
                    ]);
                    let expected = effective.bounds(old);
                    let old_ap_ref = get_normal(&annotation);
                    let old_ap = doc.resolved(&old_ap_ref).unwrap().as_stream().unwrap();
                    let old_box = parse_rect(old_ap.dict.get(b"BBox").unwrap()).unwrap();
                    let old_matrix = PdfMatrix::from_values(
                        old_ap
                            .dict
                            .get(b"Matrix")
                            .unwrap()
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(object_to_f64)
                            .collect::<Result<Vec<_>>>()
                            .unwrap()
                            .try_into()
                            .unwrap(),
                    );
                    let old_bounds = old_matrix.bounds(old_box);
                    let sx = old.width() / old_bounds.width();
                    let sy = old.height() / old_bounds.height();
                    let expected_ap = effective.concat(PdfMatrix::from_values([
                        sx,
                        0.,
                        0.,
                        sy,
                        old.x1 - sx * old_bounds.x1,
                        old.y1 - sy * old_bounds.y1,
                    ]));
                    transform_annotation_geometry(
                        &mut doc,
                        &mut annotation,
                        matrix,
                        None,
                        page_rotation,
                    )
                    .unwrap();
                    assert!(crate::text_box_appearance::near(
                        parse_rect(annotation.get(b"Rect").unwrap()).unwrap(),
                        expected,
                        0.001
                    ));
                    let normal = get_normal(&annotation);
                    let ap = doc.resolved(&normal).unwrap().as_stream().unwrap();
                    assert!(crate::text_box_appearance::near(
                        parse_rect(ap.dict.get(b"BBox").unwrap()).unwrap(),
                        expected,
                        0.001
                    ));
                    let numbers: Vec<f64> = std::str::from_utf8(&ap.content)
                        .unwrap()
                        .split_whitespace()
                        .filter_map(|n| n.parse().ok())
                        .collect();
                    assert_eq!(numbers.len(), 6);
                    for (actual, expected) in numbers.iter().zip([
                        expected_ap.a,
                        expected_ap.b,
                        expected_ap.c,
                        expected_ap.d,
                        expected_ap.e,
                        expected_ap.f,
                    ]) {
                        assert!((actual - expected).abs() < 0.001);
                    }
                    doc.set_object(id, annotation);
                    doc = Document::load_mem(&saved_bytes(&mut doc)).unwrap();
                    let entries = collect_parsed_annotations(&doc, "D:20261010000000Z").unwrap();
                    let PdfAnnotationParseEntry::TextBox(parsed) = &entries[0] else {
                        panic!("{entries:?}")
                    };
                    assert_eq!(
                        parsed.rotation,
                        (i64::from(rotation) - quarter * i64::from(step + 1)).rem_euclid(360)
                    );
                    let scale = unit_scale.powi(step + 1);
                    assert!((parsed.font_size - 10. * scale).abs() < 0.001);
                    let source = marker_rect_to_pdf_rect(
                        parsed.rect,
                        resolve_page_view(&doc, page_id).unwrap(),
                        page_rotation,
                    )
                    .unwrap();
                    for (actual, expected) in [
                        (source.width(), 80. * scale),
                        (source.height(), 40. * scale),
                        ((source.x1 + source.x2) / 2., target.0),
                        ((source.y1 + source.y2) / 2., target.1),
                    ] {
                        assert!((actual - expected).abs() < 0.002);
                    }
                    let edit = NativeMutationsFile {
                        text_boxes: vec![make_editor(
                            Some(format_pdf_object_ref(id)),
                            format!("Label {}", step + 1),
                            [source.x1, source.y1, source.x2, source.y2],
                            parsed.rotation as u16,
                            parsed.font_size,
                        )],
                        ..Default::default()
                    };
                    apply_native_mutations(&mut doc, &edit, "D:20261010000100Z").unwrap();
                    validate_text_box_document_postconditions(
                        &doc,
                        &edit.text_boxes,
                        "D:20261010000100Z",
                    )
                    .unwrap();
                    doc = Document::load_mem(&saved_bytes(&mut doc)).unwrap();
                    let entries = collect_parsed_annotations(&doc, "D:20261010000100Z").unwrap();
                    let PdfAnnotationParseEntry::TextBox(edited) = &entries[0] else {
                        panic!("{entries:?}")
                    };
                    assert_eq!(edited.text, format!("Label {}", step + 1));
                }
            }
        }
    }
}

#[test]
fn evb_affine_copy_refuses_mirror_singular_nonfinite_and_keeps_foreign_matrix() {
    use crate::split_pages::{transform_annotation_geometry, PdfMatrix};
    let (mut doc, page_id) = create_test_document();
    let editor = TextBoxMutation {
        source: None,
        original_appearance: None,
        page_rotation: None,
        page_index: 0,
        stable_key: "affine-box".into(),
        annotation_id: None,
        text: "Label".into(),
        rect: [20., 30., 60., 45.],
        rotation: 0,
        font_size: 6.,
        color: [0, 0, 0],
        author: None,
        created_at: None,
        modified_at: None,
        text_changed: None,
    };
    apply_native_mutations(
        &mut doc,
        &NativeMutationsFile {
            text_boxes: vec![editor],
            ..Default::default()
        },
        "D:20261010000000Z",
    )
    .unwrap();
    let id = get_page_annots(&doc, page_id).unwrap()[0]
        .as_reference()
        .unwrap();
    let original = doc.get_dictionary(id).unwrap().clone();
    for matrix in [
        [1., 0., 0., -1., 0., 0.],
        [1., 2., 2., 4., 0., 0.],
        [1., 0., 0., 1., f64::NAN, 0.],
    ] {
        let mut annotation = original.clone();
        assert!(transform_annotation_geometry(&mut doc, &mut annotation, matrix, None, 0).is_err());
        assert_eq!(annotation, original);
    }
    let mut foreign = original.clone();
    foreign.remove(b"EVBTextGeometry");
    let original_da = foreign.get(b"DA").unwrap().clone();
    let rect = parse_rect(foreign.get(b"Rect").unwrap()).unwrap();
    let matrix = [1., 2., 0., 4., 0., 0.];
    transform_annotation_geometry(&mut doc, &mut foreign, matrix, None, 0).unwrap();
    let expected = PdfMatrix::from_values(matrix).bounds(rect);
    assert!(crate::text_box_appearance::near(
        parse_rect(foreign.get(b"Rect").unwrap()).unwrap(),
        expected,
        0.001
    ));
    let normal = foreign
        .get(b"AP")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"N")
        .unwrap();
    let ap = doc.resolved(normal).unwrap().as_stream().unwrap();
    assert!(crate::text_box_appearance::near(
        parse_rect(ap.dict.get(b"BBox").unwrap()).unwrap(),
        expected,
        0.001
    ));
    assert_eq!(foreign.get(b"DA").unwrap(), &original_da);
    assert!(foreign.get(b"EVBTextGeometry").is_err());
}

#[test]
fn rich_text_without_plain_contents_stays_non_editable_and_editable_label_keeps_rc_until_cleared() {
    // Rich-only FreeText labels (absent, null, indirect-null, or dangling /Contents
    // with non-null /RC) must not be admitted as editable empty labels.
    let rich_only_cases = ["missing", "null", "indirect-null", "dangling"];
    for case in rich_only_cases {
        let (mut doc, page_id) = create_test_document();
        let null_id = doc.add_object(Object::Null);
        let mut dict = dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![20.into(), 20.into(), 140.into(), 60.into()],
            "DA" => Object::string_literal("/Helv 12 Tf 0 0 0 rg"),
            "NM" => Object::string_literal(format!("rich-only-{case}")),
            "RC" => Object::string_literal("<body><p>Formatted only</p></body>"),
        };
        match case {
            "missing" => {}
            "null" => dict.set("Contents", Object::Null),
            "indirect-null" => dict.set("Contents", Object::Reference(null_id)),
            "dangling" => dict.set("Contents", Object::Reference((9999, 0))),
            _ => unreachable!(),
        }
        let annot_id = doc.add_object(dict);
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(annot_id)]);
        let parsed = collect_parsed_annotations(&doc, "D:20261012000000Z").unwrap();
        assert_eq!(parsed.len(), 1, "{case}");
        assert!(
            matches!(parsed[0], PdfAnnotationParseEntry::Foreign(_)),
            "{case}: rich-only FreeText must remain Foreign/non-editable"
        );
    }

    // An imported FreeText with matching plain /Contents and /RC keeps /RC across
    // move, resize, and color change, and clears both /Contents and /RC when cleared.
    for append in [false, true] {
        let (mut doc, page_id) = create_test_document();
        let rc = Object::string_literal("<body><p><b>Label</b></p></body>");
        let annot_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![20.into(), 20.into(), 140.into(), 60.into()],
            "DA" => Object::string_literal("/Helv 12 Tf 0 0 0 rg"),
            "NM" => Object::string_literal("rich-editable"),
            "Contents" => Object::string_literal("Label"),
            "RC" => rc.clone(),
        });
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(annot_id)]);
        let parsed = collect_parsed_annotations(&doc, "D:20261012000000Z").unwrap();
        assert!(
            matches!(parsed[0], PdfAnnotationParseEntry::TextBox(_)),
            "FreeText with plain /Contents and /RC should be editable"
        );

        let edit_mutation = |rect: [f64; 4], color: [u8; 3], text: &str| NativeMutationsFile {
            text_boxes: vec![TextBoxMutation {
                page_index: 0,
                stable_key: "rich-editable".to_string(),
                annotation_id: Some(format!("{} {} R", annot_id.0, annot_id.1)),
                text: text.to_string(),
                rect,
                rotation: 0,
                page_rotation: None,
                font_size: 12.0,
                color,
                author: None,
                created_at: None,
                modified_at: None,
                source: None,
                original_appearance: None,
                text_changed: None,
            }],
            ..Default::default()
        };
        let save = |source: &Document, mutations: &NativeMutationsFile| -> Document {
            if append {
                let mut bytes = Vec::new();
                source.clone().save_to(&mut bytes).unwrap();
                Document::load_mem(
                    &append_native_mutations_to_bytes(&bytes, mutations, "D:20261012000000Z")
                        .unwrap()
                        .data,
                )
                .unwrap()
            } else {
                let mut next = source.clone();
                apply_native_mutations(&mut next, mutations, "D:20261012000000Z").unwrap();
                next
            }
        };

        // Move, resize, and change color without changing text: /RC survives.
        let moved = save(&doc, &edit_mutation([30.0, 30.0, 170.0, 80.0], [200, 20, 20], "Label"));
        let moved_dict = moved.get_dictionary(annot_id).unwrap();
        assert_eq!(moved_dict.get(b"RC").unwrap(), &rc, "append {append}");
        assert_eq!(
            pdf_string_to_text(moved_dict.get(b"Contents").unwrap()).as_deref(),
            Some("Label"),
            "append {append}"
        );

        // Explicit clear drops both /RC and plain /Contents.
        let cleared = save(&moved, &edit_mutation([30.0, 30.0, 170.0, 80.0], [200, 20, 20], ""));
        let cleared_dict = cleared.get_dictionary(annot_id).unwrap();
        assert!(!cleared_dict.has(b"RC"), "append {append}: clear must drop /RC");
        assert_eq!(
            pdf_string_to_text(cleared_dict.get(b"Contents").unwrap()).as_deref(),
            Some(""),
            "append {append}: clear must write empty /Contents"
        );
    }
}

#[test]
fn note_and_markup_move_recolour_and_explicit_clear_handle_rc_with_direct_and_indirect_popups() {
    // 1. Rich-text-only notes stay read-only, and rich-text-only highlights/FreeText stay Foreign,
    //    whether /Contents is missing, Null, or empty "" and whether /RC lives on the annotation
    //    or on a direct/indirect /Popup dictionary.
    for variant in [
        "missing-direct-rc",
        "null-direct-rc",
        "empty-direct-rc",
        "missing-direct-popup-rc",
        "missing-indirect-popup-rc",
    ] {
        let (mut doc, page_id) = create_test_document();
        let rc = Object::string_literal("<body><p>Formatted only</p></body>");
        let build_popup = |doc: &mut Document, indirect: bool, with_rc: bool| -> Object {
            let mut popup = dictionary! {
                "Type" => "Annot",
                "Subtype" => "Popup",
                "Rect" => vec![80.into(), 80.into(), 180.into(), 140.into()],
            };
            if with_rc {
                popup.set("RC", rc.clone());
            }
            if indirect {
                Object::Reference(doc.add_object(popup))
            } else {
                Object::Dictionary(popup)
            }
        };

        let mut note = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![20.into(), 20.into(), 44.into(), 44.into()],
            "NM" => Object::string_literal(format!("note-rich-{variant}")),
        };
        let mut hl = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Highlight",
            "Rect" => vec![20.into(), 100.into(), 140.into(), 120.into()],
            "QuadPoints" => vec![
                20.into(), 120.into(), 140.into(), 120.into(),
                20.into(), 100.into(), 140.into(), 100.into(),
            ],
            "NM" => Object::string_literal(format!("hl-rich-{variant}")),
        };
        let mut ft = dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => vec![20.into(), 140.into(), 140.into(), 170.into()],
            "DA" => Object::string_literal("/Helv 12 Tf 0 0 0 rg"),
            "NM" => Object::string_literal(format!("ft-rich-{variant}")),
        };
        match variant {
            "missing-direct-rc" => {
                note.set("RC", rc.clone());
                hl.set("RC", rc.clone());
                ft.set("RC", rc.clone());
            }
            "null-direct-rc" => {
                for d in [&mut note, &mut hl, &mut ft] {
                    d.set("Contents", Object::Null);
                    d.set("RC", rc.clone());
                }
            }
            "empty-direct-rc" => {
                for d in [&mut note, &mut hl, &mut ft] {
                    d.set("Contents", Object::string_literal(""));
                    d.set("RC", rc.clone());
                }
            }
            "missing-direct-popup-rc" => {
                note.set("Popup", build_popup(&mut doc, false, true));
                hl.set("Popup", build_popup(&mut doc, false, true));
                ft.set("Popup", build_popup(&mut doc, false, true));
            }
            "missing-indirect-popup-rc" => {
                note.set("Popup", build_popup(&mut doc, true, true));
                hl.set("Popup", build_popup(&mut doc, true, true));
                ft.set("Popup", build_popup(&mut doc, true, true));
            }
            _ => unreachable!(),
        }
        let note_id = doc.add_object(note);
        let hl_id = doc.add_object(hl);
        let ft_id = doc.add_object(ft);
        doc.get_dictionary_mut(page_id).unwrap().set(
            "Annots",
            vec![
                Object::Reference(note_id),
                Object::Reference(hl_id),
                Object::Reference(ft_id),
            ],
        );
        let parsed = collect_parsed_annotations(&doc, "D:20261012000000Z").unwrap();
        assert_eq!(parsed.len(), 3, "{variant}");
        match &parsed[0] {
            PdfAnnotationParseEntry::Note(n) => {
                assert!(n.read_only, "{variant}: rich-only Note must be read_only");
            }
            other => panic!("{variant}: expected read-only Note, got {other:?}"),
        }
        assert!(
            matches!(parsed[1], PdfAnnotationParseEntry::Foreign(_)),
            "{variant}: rich-only Highlight must remain Foreign"
        );
        assert!(
            matches!(parsed[2], PdfAnnotationParseEntry::Foreign(_)),
            "{variant}: rich-only FreeText must remain Foreign"
        );
    }

    // 2. Move, recolour, and explicit clear tested separately for notes and highlights with both
    //    direct and indirect popup dictionaries, across both full-save and incremental append.
    for append in [false, true] {
        for indirect_popup in [false, true] {
            for absent_contents in [false, true] {
                let (mut doc, page_id) = create_test_document();
                let rc = Object::string_literal("<body><p><b>Styled comment</b></p></body>");
                let mut note_popup = dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Popup",
                    "Rect" => vec![60.into(), 20.into(), 180.into(), 90.into()],
                    "RC" => rc.clone(),
                };
                let mut hl_popup = dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Popup",
                    "Rect" => vec![60.into(), 110.into(), 180.into(), 170.into()],
                    "RC" => rc.clone(),
                };
                if !absent_contents {
                    note_popup.set("Contents", Object::string_literal("Styled comment"));
                    hl_popup.set("Contents", Object::string_literal("Styled comment"));
                }
                let (note_popup_obj, note_popup_id) = if indirect_popup {
                    let id = doc.add_object(note_popup);
                    (Object::Reference(id), Some(id))
                } else {
                    (Object::Dictionary(note_popup), None)
                };
                let (hl_popup_obj, hl_popup_id) = if indirect_popup {
                    let id = doc.add_object(hl_popup);
                    (Object::Reference(id), Some(id))
                } else {
                    (Object::Dictionary(hl_popup), None)
                };

                let mut note_dict = dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Text",
                    "Rect" => vec![20.into(), 20.into(), 44.into(), 44.into()],
                    "C" => vec![1.0_f32.into(), 0.9_f32.into(), 0.2_f32.into()],
                    "NM" => Object::string_literal("note-rc"),
                    "RC" => rc.clone(),
                    "Popup" => note_popup_obj,
                };
                let mut hl_dict = dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Highlight",
                    "Rect" => vec![20.into(), 110.into(), 140.into(), 130.into()],
                    "QuadPoints" => vec![
                        20.into(), 130.into(), 140.into(), 130.into(),
                        20.into(), 110.into(), 140.into(), 110.into(),
                    ],
                    "C" => vec![1.0_f32.into(), 1.0_f32.into(), 0.0_f32.into()],
                    "NM" => Object::string_literal("hl-rc"),
                    "RC" => rc.clone(),
                    "Popup" => hl_popup_obj,
                };
                if !absent_contents {
                    note_dict.set("Contents", Object::string_literal("Styled comment"));
                    hl_dict.set("Contents", Object::string_literal("Styled comment"));
                }
                let note_id = doc.add_object(note_dict);
                let hl_id = doc.add_object(hl_dict);
                let mut annots = vec![Object::Reference(note_id), Object::Reference(hl_id)];
                if let Some(id) = note_popup_id {
                    annots.push(Object::Reference(id));
                }
                if let Some(id) = hl_popup_id {
                    annots.push(Object::Reference(id));
                }
                doc.get_dictionary_mut(page_id)
                    .unwrap()
                    .set("Annots", annots);

                let save = |source: &Document, mutations: &NativeMutationsFile| -> Document {
                    if append {
                        let mut bytes = Vec::new();
                        source.clone().save_to(&mut bytes).unwrap();
                        Document::load_mem(
                            &append_native_mutations_to_bytes(&bytes, mutations, "D:20261012000000Z")
                                .unwrap()
                                .data,
                        )
                        .unwrap()
                    } else {
                        let mut next = source.clone();
                        apply_native_mutations(&mut next, mutations, "D:20261012000000Z").unwrap();
                        next
                    }
                };
                fn popup_dict(
                    doc: &Document,
                    owner: ObjectId,
                    indirect_id: Option<ObjectId>,
                ) -> &Dictionary {
                    match indirect_id {
                        Some(id) => doc.get_dictionary(id).unwrap(),
                        None => doc
                            .get_dictionary(owner)
                            .unwrap()
                            .get(b"Popup")
                            .unwrap()
                            .as_dict()
                            .unwrap(),
                    }
                }
                let plain = if absent_contents { "" } else { "Styled comment" };
                let case = format!("append={append} indirect={indirect_popup} absent={absent_contents}");

                // (a) Move only (`text_changed: Some(false)`): /RC stays on note, highlight, and both popups.
                let moved = save(
                    &doc,
                    &NativeMutationsFile {
                        updates: vec![NoteTextUpdate {
                            object_number: note_id.0,
                            generation_number: note_id.1,
                            text: plain.to_string(),
                            text_changed: Some(false),
                        }],
                        geometry_updates: vec![NoteGeometryUpdate {
                            object_number: note_id.0,
                            generation_number: note_id.1,
                            page_index: 0,
                            marker_rect: MarkerRect {
                                left: 0.25,
                                top: 0.25,
                                width: 0.04,
                                height: 0.04,
                            },
                            color: Some(Some("#ffe633".to_string())),
                            open: Some(false),
                        }],
                        markup: Some(MarkupMutation {
                            hints: vec![MarkupSubtypeHint {
                                subtype: "Highlight".to_string(),
                                page_index: 0,
                                marker_rect: MarkerRect {
                                    left: 0.15,
                                    top: 0.35,
                                    width: 0.4,
                                    height: 0.08,
                                },
                                markup_geometry: Some(vec![MarkerRect {
                                    left: 0.15,
                                    top: 0.35,
                                    width: 0.4,
                                    height: 0.08,
                                }]),
                                annotation_id: Some(format!("{} {} R", hl_id.0, hl_id.1)),
                                app_annotation_id: Some("hl-rc".to_string()),
                                color: Some("#ffff00".to_string()),
                                author: None,
                                created_at: None,
                                modified_at: None,
                                contents: Some(plain.to_string()),
                                text_changed: Some(false),
                                id: None,
                                page_markup_index: Some(0),
                                source: Some("editor".to_string()),
                                opacity: Some(1.0),
                                recovery_data: None,
                            }],
                        }),
                        ..Default::default()
                    },
                );
                assert_eq!(moved.get_dictionary(note_id).unwrap().get(b"RC").unwrap(), &rc, "move note {case}");
                assert_eq!(popup_dict(&moved, note_id, note_popup_id).get(b"RC").unwrap(), &rc, "move note popup {case}");
                assert_eq!(moved.get_dictionary(hl_id).unwrap().get(b"RC").unwrap(), &rc, "move hl {case}");
                assert_eq!(popup_dict(&moved, hl_id, hl_popup_id).get(b"RC").unwrap(), &rc, "move hl popup {case}");
                if absent_contents {
                    assert!(
                        !moved.get_dictionary(note_id).unwrap().has(b"Contents"),
                        "move must not fabricate empty /Contents over rich-only note ({case})"
                    );
                    assert!(
                        !moved.get_dictionary(hl_id).unwrap().has(b"Contents"),
                        "move must not fabricate empty /Contents over rich-only highlight ({case})"
                    );
                }

                // (b) Recolour only (`text_changed: Some(false)`): /RC stays on note, highlight, and both popups.
                let recoloured = save(
                    &moved,
                    &NativeMutationsFile {
                        geometry_updates: vec![NoteGeometryUpdate {
                            object_number: note_id.0,
                            generation_number: note_id.1,
                            page_index: 0,
                            marker_rect: MarkerRect {
                                left: 0.25,
                                top: 0.25,
                                width: 0.04,
                                height: 0.04,
                            },
                            color: Some(Some("#22aa44".to_string())),
                            open: Some(false),
                        }],
                        markup: Some(MarkupMutation {
                            hints: vec![MarkupSubtypeHint {
                                subtype: "Highlight".to_string(),
                                page_index: 0,
                                marker_rect: MarkerRect {
                                    left: 0.15,
                                    top: 0.35,
                                    width: 0.4,
                                    height: 0.08,
                                },
                                markup_geometry: Some(vec![MarkerRect {
                                    left: 0.15,
                                    top: 0.35,
                                    width: 0.4,
                                    height: 0.08,
                                }]),
                                annotation_id: Some(format!("{} {} R", hl_id.0, hl_id.1)),
                                app_annotation_id: Some("hl-rc".to_string()),
                                color: Some("#33cc66".to_string()),
                                author: None,
                                created_at: None,
                                modified_at: None,
                                contents: None,
                                text_changed: Some(false),
                                id: None,
                                page_markup_index: Some(0),
                                source: Some("editor".to_string()),
                                opacity: Some(0.8),
                                recovery_data: None,
                            }],
                        }),
                        ..Default::default()
                    },
                );
                assert_eq!(recoloured.get_dictionary(note_id).unwrap().get(b"RC").unwrap(), &rc, "recolour note {case}");
                assert_eq!(popup_dict(&recoloured, note_id, note_popup_id).get(b"RC").unwrap(), &rc, "recolour note popup {case}");
                assert_eq!(recoloured.get_dictionary(hl_id).unwrap().get(b"RC").unwrap(), &rc, "recolour hl {case}");
                assert_eq!(popup_dict(&recoloured, hl_id, hl_popup_id).get(b"RC").unwrap(), &rc, "recolour hl popup {case}");

                // (c) Explicit clear (`text_changed: Some(true)` with ""): /RC is removed from
                //     note, highlight, and both direct and indirect popups, and /Contents becomes "".
                let cleared = save(
                    &recoloured,
                    &NativeMutationsFile {
                        updates: vec![NoteTextUpdate {
                            object_number: note_id.0,
                            generation_number: note_id.1,
                            text: String::new(),
                            text_changed: Some(true),
                        }],
                        markup: Some(MarkupMutation {
                            hints: vec![MarkupSubtypeHint {
                                subtype: "Highlight".to_string(),
                                page_index: 0,
                                marker_rect: MarkerRect {
                                    left: 0.15,
                                    top: 0.35,
                                    width: 0.4,
                                    height: 0.08,
                                },
                                markup_geometry: Some(vec![MarkerRect {
                                    left: 0.15,
                                    top: 0.35,
                                    width: 0.4,
                                    height: 0.08,
                                }]),
                                annotation_id: Some(format!("{} {} R", hl_id.0, hl_id.1)),
                                app_annotation_id: Some("hl-rc".to_string()),
                                color: Some("#33cc66".to_string()),
                                author: None,
                                created_at: None,
                                modified_at: None,
                                contents: Some(String::new()),
                                text_changed: Some(true),
                                id: None,
                                page_markup_index: Some(0),
                                source: Some("editor".to_string()),
                                opacity: Some(0.8),
                                recovery_data: None,
                            }],
                        }),
                        ..Default::default()
                    },
                );
                assert!(!cleared.get_dictionary(note_id).unwrap().has(b"RC"), "clear note {case}");
                assert!(!popup_dict(&cleared, note_id, note_popup_id).has(b"RC"), "clear note popup {case}");
                assert_eq!(
                    pdf_string_to_text(cleared.get_dictionary(note_id).unwrap().get(b"Contents").unwrap()).as_deref(),
                    Some(""),
                    "clear note contents {case}"
                );
                assert!(!cleared.get_dictionary(hl_id).unwrap().has(b"RC"), "clear hl {case}");
                assert!(!popup_dict(&cleared, hl_id, hl_popup_id).has(b"RC"), "clear hl popup {case}");
                assert_eq!(
                    pdf_string_to_text(cleared.get_dictionary(hl_id).unwrap().get(b"Contents").unwrap()).as_deref(),
                    Some(""),
                    "clear hl contents {case}"
                );
            }
        }
    }
}

#[test]
fn restored_note_and_highlight_handle_rc_in_direct_and_indirect_popups() {
    let rc = Object::string_literal("<body><p><b>Original rich</b></p></body>");
    let modified = "D:20261227030000Z";
    for direct_popup in [false, true] {
        for incremental in [false, true] {
            let mut doc = create_opening_page_test_document(1);
            let page_id = doc.get_pages()[&1];

            let mut note_dict = dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Name" => "Note",
                "NM" => Object::string_literal("note-rec-rc"),
                "P" => page_id,
                "Rect" => vec![20.into(), 60.into(), 44.into(), 84.into()],
                "Contents" => Object::string_literal("Original note"),
                "RC" => rc.clone(),
                "C" => vec![1.0_f32.into(), 0.8_f32.into(), 0.2_f32.into()],
                "T" => Object::string_literal("Alice"),
            };
            let mut hl_dict = dictionary! {
                "Type" => "Annot",
                "Subtype" => "Highlight",
                "NM" => Object::string_literal("hl-rec-rc"),
                "P" => page_id,
                "Rect" => vec![20.into(), 20.into(), 160.into(), 40.into()],
                "QuadPoints" => vec![
                    20.into(), 40.into(), 160.into(), 40.into(),
                    20.into(), 20.into(), 160.into(), 20.into(),
                ],
                "Contents" => Object::string_literal("Original highlight"),
                "RC" => rc.clone(),
                "C" => vec![1.0_f32.into(), 1.0_f32.into(), 0.0_f32.into()],
                "CA" => 1.0_f32,
                "T" => Object::string_literal("Alice"),
            };
            let note_id = doc.new_object_id();
            let hl_id = doc.new_object_id();
            let mut page_annots = vec![Object::Reference(note_id), Object::Reference(hl_id)];

            let build_popup = |parent: ObjectId, text: &str| {
                dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Popup",
                    "Parent" => parent,
                    "P" => page_id,
                    "Rect" => vec![20.into(), 20.into(), 140.into(), 60.into()],
                    "Contents" => Object::string_literal(text),
                    "RC" => rc.clone(),
                    "T" => Object::string_literal("Alice"),
                }
            };
            if direct_popup {
                note_dict.set(
                    "Popup",
                    Object::Dictionary(build_popup(note_id, "Original note")),
                );
                hl_dict.set(
                    "Popup",
                    Object::Dictionary(build_popup(hl_id, "Original highlight")),
                );
            } else {
                let np = doc.add_object(build_popup(note_id, "Original note"));
                let hp = doc.add_object(build_popup(hl_id, "Original highlight"));
                note_dict.set("Popup", Object::Reference(np));
                hl_dict.set("Popup", Object::Reference(hp));
                page_annots.push(Object::Reference(np));
                page_annots.push(Object::Reference(hp));
            }
            // Give both the note and highlight a reply so annotation_parse captures
            // recovery_data for both through the real recovery pipeline.
            let note_reply_id = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "P" => page_id,
                "IRT" => note_id,
                "RT" => "R",
                "Rect" => vec![20.into(), 60.into(), 40.into(), 80.into()],
                "Contents" => Object::string_literal("Note reply"),
                "T" => Object::string_literal("Bob"),
            });
            let reply_id = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "P" => page_id,
                "IRT" => hl_id,
                "RT" => "R",
                "Rect" => vec![20.into(), 20.into(), 40.into(), 40.into()],
                "Contents" => Object::string_literal("Reply"),
                "T" => Object::string_literal("Bob"),
            });
            page_annots.push(Object::Reference(note_reply_id));
            page_annots.push(Object::Reference(reply_id));
            doc.set_object(note_id, Object::Dictionary(note_dict));
            doc.set_object(hl_id, Object::Dictionary(hl_dict));
            doc.get_dictionary_mut(page_id)
                .unwrap()
                .set("Annots", page_annots);

            let parsed = collect_parsed_annotations(&doc, modified).unwrap();
            let note_recovery = parsed
                .iter()
                .find_map(|entry| match entry {
                    PdfAnnotationParseEntry::Note(n) if n.name == "note-rec-rc" => {
                        n.recovery_data.clone()
                    }
                    _ => None,
                })
                .expect("note must capture recovery_data");
            let hl_recovery = parsed
                .iter()
                .find_map(|entry| match entry {
                    PdfAnnotationParseEntry::Highlight(h) if h.name == "hl-rec-rc" => {
                        h.recovery_data.clone()
                    }
                    _ => None,
                })
                .expect("highlight with reply must capture recovery_data");

            let save = |base: &Document, mutations: &NativeMutationsFile| -> Document {
                let mut bytes = Vec::new();
                base.clone().save_to(&mut bytes).unwrap();
                if incremental {
                    let appended =
                        append_native_mutations_to_bytes(&bytes, mutations, modified).unwrap();
                    Document::load_mem(&appended.data).unwrap()
                } else {
                    let mut next = base.clone();
                    apply_native_mutations(&mut next, mutations, modified).unwrap();
                    next
                }
            };

            // Step 1: Delete both and Save.
            let deleted = save(
                &doc,
                &NativeMutationsFile {
                    deletes: vec![
                        AnnotationDelete {
                            page_index: 0,
                            object_number: Some(note_id.0),
                            generation_number: Some(note_id.1),
                            stable_key: Some("note-rec-rc".to_string()),
                            created_at: None,
                        },
                        AnnotationDelete {
                            page_index: 0,
                            object_number: Some(hl_id.0),
                            generation_number: Some(hl_id.1),
                            stable_key: Some("hl-rec-rc".to_string()),
                            created_at: None,
                        },
                    ],
                    ..Default::default()
                },
            );

            let find_by_nm = |d: &Document, nm: &str| -> ObjectId {
                let annots = get_page_annots(d, d.get_pages()[&1]).unwrap();
                annots
                    .iter()
                    .filter_map(|o| o.as_reference().ok())
                    .find(|&id| {
                        d.get_dictionary(id)
                            .ok()
                            .and_then(read_annotation_name)
                            .as_deref()
                            == Some(nm)
                    })
                    .expect("restored annotation must exist")
            };
            let resolve_popup = |d: &Document, root: ObjectId| -> Dictionary {
                match d.get_dictionary(root).unwrap().get(b"Popup").unwrap() {
                    Object::Dictionary(dict) => dict.clone(),
                    Object::Reference(id) => d.get_dictionary(*id).unwrap().clone(),
                    other => panic!("unexpected /Popup: {other:?}"),
                }
            };

            let build_restore =
                |note_text: &str, hl_text: &str, text_changed: bool| NativeMutationsFile {
                    notes: vec![TextNote {
                        recovery_data: Some(note_recovery.clone()),
                        page_index: 0,
                        stable_key: "note-rec-rc".to_string(),
                        text: note_text.to_string(),
                        text_changed: Some(text_changed),
                        marker_rect: MarkerRect {
                            left: 0.3,
                            top: 0.3,
                            width: 0.04,
                            height: 0.04,
                        },
                        author: Some("Alice".to_string()),
                        color: Some("#22aa44".to_string()),
                        created_at: None,
                        open: false,
                    }],
                    markup: Some(MarkupMutation {
                        hints: vec![MarkupSubtypeHint {
                            subtype: "Highlight".to_string(),
                            page_index: 0,
                            marker_rect: MarkerRect {
                                left: 0.2,
                                top: 0.4,
                                width: 0.3,
                                height: 0.06,
                            },
                            markup_geometry: Some(vec![MarkerRect {
                                left: 0.2,
                                top: 0.4,
                                width: 0.3,
                                height: 0.06,
                            }]),
                            annotation_id: None,
                            app_annotation_id: Some("hl-rec-rc".to_string()),
                            color: Some("#33cc66".to_string()),
                            author: Some("Alice".to_string()),
                            created_at: None,
                            modified_at: None,
                            contents: Some(hl_text.to_string()),
                            text_changed: Some(text_changed),
                            id: None,
                            page_markup_index: None,
                            source: Some("editor".to_string()),
                            opacity: Some(1.0),
                            recovery_data: Some(hl_recovery.clone()),
                        }],
                    }),
                    ..Default::default()
                };

            let case = format!("direct_popup={direct_popup} incremental={incremental}");

            // Case A: Geometry-only restore (text_changed: false) keeps /RC on both root and popup.
            let geom_restored = save(
                &deleted,
                &build_restore("Original note", "Original highlight", false),
            );
            let rn = find_by_nm(&geom_restored, "note-rec-rc");
            let rh = find_by_nm(&geom_restored, "hl-rec-rc");
            assert_eq!(
                geom_restored
                    .get_dictionary(rn)
                    .unwrap()
                    .get(b"RC")
                    .unwrap(),
                &rc,
                "geom note root {case}"
            );
            assert_eq!(
                resolve_popup(&geom_restored, rn).get(b"RC").unwrap(),
                &rc,
                "geom note popup {case}"
            );
            assert_eq!(
                geom_restored
                    .get_dictionary(rh)
                    .unwrap()
                    .get(b"RC")
                    .unwrap(),
                &rc,
                "geom hl root {case}"
            );
            assert_eq!(
                resolve_popup(&geom_restored, rh).get(b"RC").unwrap(),
                &rc,
                "geom hl popup {case}"
            );

            // Case B: Edit restore (text_changed: true) updates text and drops /RC on both root and popup.
            let edited = save(
                &deleted,
                &build_restore("Edited note", "Edited highlight", true),
            );
            let en = find_by_nm(&edited, "note-rec-rc");
            let eh = find_by_nm(&edited, "hl-rec-rc");
            for (label, id, expected) in
                [("note", en, "Edited note"), ("hl", eh, "Edited highlight")]
            {
                let root_dict = edited.get_dictionary(id).unwrap();
                let pop = resolve_popup(&edited, id);
                assert!(
                    !root_dict.has(b"RC"),
                    "edit {label} root must drop /RC ({case})"
                );
                assert!(!pop.has(b"RC"), "edit {label} popup must drop /RC ({case})");
                assert_eq!(
                    pdf_string_to_text(root_dict.get(b"Contents").unwrap()).as_deref(),
                    Some(expected),
                    "edit {label} root contents ({case})"
                );
                assert_eq!(
                    pdf_string_to_text(pop.get(b"Contents").unwrap()).as_deref(),
                    Some(expected),
                    "edit {label} popup contents ({case})"
                );
            }

            // Case C: Explicit clear restore (text_changed: true with "") clears text and drops /RC on both root and popup.
            let cleared = save(&deleted, &build_restore("", "", true));
            let cn = find_by_nm(&cleared, "note-rec-rc");
            let ch = find_by_nm(&cleared, "hl-rec-rc");
            for (label, id) in [("note", cn), ("hl", ch)] {
                let root_dict = cleared.get_dictionary(id).unwrap();
                let pop = resolve_popup(&cleared, id);
                assert!(
                    !root_dict.has(b"RC"),
                    "clear {label} root must drop /RC ({case})"
                );
                assert!(
                    !pop.has(b"RC"),
                    "clear {label} popup must drop /RC ({case})"
                );
                assert_eq!(
                    pdf_string_to_text(root_dict.get(b"Contents").unwrap()).as_deref(),
                    Some(""),
                    "clear {label} root contents ({case})"
                );
                assert_eq!(
                    pdf_string_to_text(pop.get(b"Contents").unwrap()).as_deref(),
                    Some(""),
                    "clear {label} popup contents ({case})"
                );
            }
        }
    }
}
