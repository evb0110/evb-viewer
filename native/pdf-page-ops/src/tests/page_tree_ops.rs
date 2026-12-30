#[test]
fn a_deletion_drops_the_bookmarks_of_its_pages_and_keeps_their_children() {
    // Page two owns both an explicit destination and the nested named GoTo.
    // An unrelated branch with the same title is closed and has a remote child.
    let input = include_bytes!("../../tests/fixtures/delete-outlines.pdf");
    let edited =
        page_structure_bytes(PageStructureEdit::DeleteAndPruneBookmarks(&[2]), &[input]).unwrap();
    let pdf = Document::load_mem(&edited.data).unwrap();
    let dictionary = |node: &Dictionary, key: &[u8]| {
        pdf.get_dictionary(node.get(key).unwrap().as_reference().unwrap())
            .unwrap()
    };
    let root = dictionary(pdf.catalog().unwrap(), b"Outlines");
    let survivor = dictionary(root, b"First");
    assert_eq!(
        survivor.get(b"Title").unwrap().as_str().unwrap(),
        b"Survivor"
    );
    assert_eq!(
        survivor.get(b"Dest").unwrap().as_array().unwrap()[0],
        Object::Reference(pdf.get_pages()[&2])
    );
    let closed = dictionary(survivor, b"Next");
    assert_eq!(closed.get(b"Title").unwrap().as_str().unwrap(), b"Same");
    assert_eq!(closed.get(b"Count").unwrap().as_i64().unwrap(), -1);
    let remote = dictionary(closed, b"First")
        .get(b"A")
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(remote.get(b"S").unwrap().as_name().unwrap(), b"GoToR");
    assert_eq!(remote.get(b"F").unwrap().as_str().unwrap(), b"other.pdf");
    assert_eq!(
        remote.get(b"D").unwrap().as_array().unwrap()[0],
        Object::Integer(1)
    );
    let folder = dictionary(closed, b"Next");
    assert_eq!(folder.get(b"Title").unwrap().as_str().unwrap(), b"Folder");
    assert_eq!(
        dictionary(folder, b"First")
            .get(b"Title")
            .unwrap()
            .as_str()
            .unwrap(),
        b"Unresolved"
    );
    assert!(folder.get(b"Next").is_err());

    // Extract still preserves the heading without its deleted destination.
    let extracted = extract_browser_pdf_pages(input, &[1, 3]).unwrap();
    let copy = Document::load_mem(&extracted.data).unwrap();
    let root = copy
        .catalog()
        .unwrap()
        .get_deref(b"Outlines", &copy)
        .unwrap()
        .as_dict()
        .unwrap();
    let first = root.get_deref(b"First", &copy).unwrap().as_dict().unwrap();
    assert_eq!(first.get(b"Title").unwrap().as_str().unwrap(), b"Same");
    assert!(first.get(b"Dest").is_err());
}

#[test]
fn deleting_an_outlined_page_does_not_resurrect_it() {
    let mut source = Document::with_version("1.4");
    let pages_id = source.new_object_id();
    let page_ids = [200i64, 300, 400]
        .iter()
        .map(|width| {
            source.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), (*width).into(), 100.into()],
            })
        })
        .collect::<Vec<_>>();
    source.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => page_ids.len() as i64,
        },
    );
    let content = source.add_object(Stream::new(dictionary! {}, b"% removed-content".to_vec()));
    source
        .get_dictionary_mut(page_ids[1])
        .unwrap()
        .set("Contents", content);
    let hidden = source.add_object(dictionary! {"Data" => vec![Object::Reference(content)]});
    let note = source.add_object(dictionary! {"Value" => 42});
    let outline_item = source.add_object(dictionary! {
        "PrivatePage" => page_ids[1], "PrivateContent" => hidden, "PrivateNote" => note,
        "Dangling" => Object::Reference((500, 0)),
        "Title" => Object::string_literal("Deleted page"),
        "Dest" => vec![Object::Reference(page_ids[1]), Object::Name(b"Fit".to_vec())],
    });
    let outlines = source.add_object(dictionary! {
        "Type" => "Outlines",
        "First" => outline_item,
        "Last" => outline_item,
        "Count" => 1,
    });
    source
        .get_dictionary_mut(outline_item)
        .unwrap()
        .set("Parent", outlines);
    let catalog = source.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => outlines,
    });
    source.trailer.set("Root", catalog);
    let mut source_bytes = Vec::new();
    source.save_to(&mut source_bytes).unwrap();

    for result in [
        delete_browser_pdf_pages(&source_bytes, &[2]),
        extract_browser_pdf_pages(&source_bytes, &[1, 3]),
    ] {
        let result = result.unwrap();
        let output = Document::load_mem(&result.data).unwrap();

        assert_eq!(output.get_pages().len(), 2);
        assert_eq!(
            output
                .objects
                .values()
                .filter(|v| v.as_dict().is_ok_and(|d| d
                    .get(b"Type")
                    .and_then(Object::as_name)
                    .ok()
                    == Some(b"Page")))
                .count(),
            2
        );
        let root = output
            .catalog()
            .unwrap()
            .get_deref(b"Outlines", &output)
            .unwrap()
            .as_dict()
            .unwrap();
        let first_item = root
            .get_deref(b"First", &output)
            .unwrap()
            .as_dict()
            .unwrap();
        for key in [b"PrivatePage".as_slice(), b"PrivateContent", b"Dangling"] {
            assert!(!first_item.has(key), "{first_item:?}");
        }
        assert_eq!(
            first_item
                .get_deref(b"PrivateNote", &output)
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"Value")
                .unwrap(),
            &Object::Integer(42)
        );
        assert!(!output.objects.values().any(|v| v
            .as_stream()
            .is_ok_and(|s| s.content == b"% removed-content")));
        assert_eq!(
            first_item.get(b"Title").unwrap().as_str().unwrap(),
            b"Deleted page"
        );
        assert!(
            first_item.get(b"Dest").is_err(),
            "excluded outline destination must be removed instead of writing [null /Fit]"
        );
    }
}

#[test]
fn bookmarks_follow_their_own_structure_element_across_page_edits() {
    let (mut doc, catalog, page, _) = ws09_two_page_doc();
    let root = doc.new_object_id();
    let element =
        doc.add_object(dictionary! {"Type"=>"StructElem", "P"=>root, "Pg"=>page, "S"=>"P", "K"=>0});
    let parents =
        doc.add_object(dictionary! {"Nums"=>vec![0.into(), Object::Array(vec![element.into()])]});
    doc.set_object(root, dictionary! {"Type"=>"StructTreeRoot", "K"=>vec![Object::Reference(element)], "ParentTree"=>parents});
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("StructParents", 0);
    let outlines = doc.new_object_id();
    let item = doc.add_object(
        dictionary! {"Parent"=>outlines, "Title"=>Object::string_literal("Section"),
        "Dest"=>vec![page.into(), Object::Name(b"Fit".to_vec())], "SE"=>element, "Private"=>9},
    );
    doc.set_object(
        outlines,
        dictionary! {"Type"=>"Outlines", "First"=>item, "Last"=>item, "Count"=>1, "Custom"=>7},
    );
    let cat = doc.get_dictionary_mut(catalog).unwrap();
    cat.set("Outlines", outlines);
    cat.set("StructTreeRoot", root);
    let bytes = ws09_save(&mut doc);
    let preserved = crate::split_pages::split_pages_bytes(
        &bytes,
        &ws09_split_instructions(&[(0, 200., 100.), (1, 300., 120.)]),
    )
    .unwrap()
    .data;
    for (data, targets) in [
        (preserved, vec![1]),
        (
            delete_browser_pdf_pages(&bytes, &[2]).unwrap().data,
            vec![1],
        ),
        (
            reorder_browser_pdf_pages(&bytes, &[2, 1]).unwrap().data,
            vec![2],
        ),
        (
            insert_browser_pdf_pages(&bytes, &bytes, 1).unwrap().data,
            vec![1, 2],
        ),
        (
            page_structure_bytes(PageStructureEdit::Merge, &[&bytes, &bytes])
                .unwrap()
                .data,
            vec![1, 3],
        ),
    ] {
        let pdf = Document::load_mem(&data).unwrap();
        let cat = pdf.catalog().unwrap();
        let tree = cat
            .get_deref(b"StructTreeRoot", &pdf)
            .unwrap()
            .as_dict()
            .unwrap();
        let elements = tree.get(b"K").unwrap().as_array().unwrap();
        let root = cat.get_deref(b"Outlines", &pdf).unwrap().as_dict().unwrap();
        assert_eq!(root.get(b"Custom").unwrap(), &Object::Integer(7));
        let mut next = root.get(b"First");
        for n in targets {
            let item = pdf.resolved(next.unwrap()).unwrap().as_dict().unwrap();
            let se = item.get(b"SE").unwrap();
            assert!(elements.contains(se));
            let page = Object::Reference(pdf.get_pages()[&n]);
            assert_eq!(
                pdf.resolved(se)
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get(b"Pg")
                    .unwrap(),
                &page
            );
            assert_eq!(item.get(b"Dest").unwrap().as_array().unwrap()[0], page);
            assert_eq!(item.get(b"Private").unwrap(), &Object::Integer(9));
            next = item.get(b"Next");
        }
        assert!(next.is_err());
    }
}

#[test]
fn page_subset_operations_preserve_and_remap_outlines_and_page_labels() {
    fn document_with_pages(widths: &[i64]) -> (Document, ObjectId, Vec<ObjectId>) {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        let page_ids = widths
            .iter()
            .map(|width| {
                document.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), (*width).into(), 100.into()],
                })
            })
            .collect::<Vec<_>>();
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
                "Count" => page_ids.len() as i64,
            },
        );
        (document, pages_id, page_ids)
    }

    let (mut source, pages_id, source_pages) = document_with_pages(&[200, 300, 400]);
    let page_label_nums = source.add_object(vec![
        Object::Integer(0),
        Object::Dictionary(dictionary! {"S" => "D", "St" => 1}),
        Object::Integer(1),
        Object::Dictionary(dictionary! {"S" => "R", "St" => 1}),
    ]);
    let page_label_leaf = source.add_object(dictionary! {
        "Limits" => vec![Object::Integer(0), Object::Integer(1)],
        "Nums" => page_label_nums,
    });
    let page_label_branch = source.add_object(dictionary! {
        "Limits" => vec![Object::Integer(0), Object::Integer(1)],
        "Kids" => vec![Object::Reference(page_label_leaf)],
    });
    let page_labels = source.add_object(dictionary! {
        "Kids" => vec![Object::Reference(page_label_branch)],
    });
    let outline_item = source.add_object(dictionary! {
        "Title" => Object::string_literal("Page three"),
        "Dest" => vec![Object::Reference(source_pages[2]), Object::Name(b"Fit".to_vec())],
    });
    let outlines = source.add_object(dictionary! {
        "Type" => "Outlines",
        "First" => outline_item,
        "Last" => outline_item,
        "Count" => 1,
    });
    source
        .get_dictionary_mut(outline_item)
        .unwrap()
        .set("Parent", outlines);
    let catalog = source.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "PageLabels" => page_labels,
        "Outlines" => outlines,
    });
    source.trailer.set("Root", catalog);

    let (mut insertion, insertion_pages_id, insertion_pages) = document_with_pages(&[500]);
    let insertion_catalog = insertion.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => insertion_pages_id,
    });
    insertion.trailer.set("Root", insertion_catalog);

    let mut source_bytes = Vec::new();
    source.save_to(&mut source_bytes).unwrap();
    let mut insertion_bytes = Vec::new();
    insertion.save_to(&mut insertion_bytes).unwrap();

    let cases = [
        (
            delete_browser_pdf_pages(&source_bytes, &[2]).unwrap(),
            2,
            400.0,
            vec!["1", "II"],
        ),
        (
            reorder_browser_pdf_pages(&source_bytes, &[3, 1, 2]).unwrap(),
            1,
            400.0,
            vec!["II", "1", "I"],
        ),
        (
            insert_browser_pdf_pages(&source_bytes, &insertion_bytes, 1).unwrap(),
            4,
            400.0,
            vec!["1", "2", "I", "II"],
        ),
    ];
    let _ = insertion_pages;

    for (result, expected_page_number, expected_width, expected_labels) in cases {
        let output = Document::load_mem(&result.data).unwrap();
        let catalog = output.catalog().unwrap();
        assert_eq!(page_label_texts(&output), expected_labels);
        let outlines_id = catalog.get(b"Outlines").unwrap().as_reference().unwrap();
        let outlines = output.get_dictionary(outlines_id).unwrap();
        let first_id = outlines.get(b"First").unwrap().as_reference().unwrap();
        let destination = output
            .get_dictionary(first_id)
            .unwrap()
            .get(b"Dest")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .as_reference()
            .unwrap();
        assert_eq!(
            resolve_inherited_box(&output, destination, b"MediaBox")
                .unwrap()
                .width(),
            expected_width,
        );
        assert_eq!(
            output.get_pages().get(&expected_page_number),
            Some(&destination)
        );
    }
}

#[test]
fn browser_page_label_rewrites_preserve_text_encoding_and_pdf_alphabetic_sequence() {
    let mut source = Document::with_version("1.4");
    let pages_id = source.new_object_id();
    let page_ids = (0..109)
        .map(|_| {
            source.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            })
        })
        .collect::<Vec<_>>();
    source.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => page_ids.len() as i64,
        },
    );
    let page_labels = source.add_object(dictionary! {
        "Nums" => vec![
            Object::Integer(0),
            dictionary! {
                "S" => "a",
                "P" => Object::String(vec![0x8b], StringFormat::Literal),
            }
            .into(),
            Object::Integer(54),
            dictionary! {
                "S" => "A",
                "P" => lopdf::text_string("№"),
            }
            .into(),
            Object::Integer(107),
            dictionary! {"P" => lopdf::text_string("front-")}.into(),
        ],
    });
    let catalog = source.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "PageLabels" => page_labels,
    });
    source.trailer.set("Root", catalog);

    let mut source_bytes = Vec::new();
    source.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    source.save_to(&mut source_bytes).unwrap();
    let selected_pages = [1, 26, 27, 28, 52, 53, 55, 80, 81, 82, 106, 107, 108];
    let result = extract_browser_pdf_pages(&source_bytes, &selected_pages).unwrap();
    // Poppler reports a cross-reference section without object 0 as invalid.
    assert!(result.data.windows(18).any(|entry| entry == b"0000000000 65535 f"));
    let output = Document::load_mem(&result.data).unwrap();
    let labels = page_label_texts(&output);

    assert_eq!(
        labels,
        [
            "‰a", "‰z", "‰aa", "‰bb", "‰zz", "‰aaa", "№A", "№Z", "№AA", "№BB", "№ZZ", "№AAA",
            "front-",
        ]
    );
}

#[test]
fn browser_page_label_rewrites_preserve_utf16_prefixes() {
    let mut source = Document::with_version("1.4");
    let pages_id = source.new_object_id();
    let page_ids = (0..3)
        .map(|_| {
            source.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            })
        })
        .collect::<Vec<_>>();
    source.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => page_ids.len() as i64,
        },
    );
    let page_labels = source.add_object(dictionary! {
        "Nums" => vec![
            Object::Integer(0),
            dictionary! {
                "S" => "D",
                "P" => Object::String(
                    vec![0xfe, 0xff, 0x04, 0x13],
                    StringFormat::Hexadecimal,
                ),
            }
            .into(),
            Object::Integer(1),
            dictionary! {
                "S" => "a",
                "P" => Object::String(vec![0x8b], StringFormat::Literal),
            }
            .into(),
        ],
    });
    let catalog = source.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "PageLabels" => page_labels,
    });
    source.trailer.set("Root", catalog);

    let mut source_bytes = Vec::new();
    source.save_to(&mut source_bytes).unwrap();
    let result = extract_browser_pdf_pages(&source_bytes, &[1, 2, 3]).unwrap();
    let output = Document::load_mem(&result.data).unwrap();
    let labels = page_label_texts(&output);

    assert_eq!(labels, ["Г1", "‰a", "‰b"]);
}

#[test]
fn browser_page_label_rewrites_skip_malformed_file_origin_prefixes() {
    let (mut source, _) = create_test_document();
    let page_labels = source.add_object(dictionary! {
        "Nums" => vec![
            Object::Integer(0),
            dictionary! {
                "S" => "D",
                "P" => Object::String(
                    vec![0xfe, 0xff, 0xd8, 0x00],
                    StringFormat::Hexadecimal,
                ),
            }
            .into(),
        ],
    });
    source
        .get_dictionary_mut(source.root_id().unwrap())
        .unwrap()
        .set("PageLabels", page_labels);
    let mut source_bytes = Vec::new();
    source.save_to(&mut source_bytes).unwrap();

    let extracted = extract_browser_pdf_pages(&source_bytes, &[1]).unwrap();
    let output = Document::load_mem(&extracted.data).unwrap();
    assert_eq!(page_label_texts(&output), ["1"]);
}

#[test]
fn page_subset_operations_preserve_forward_page_owned_destinations() {
    fn destination(page_id: ObjectId) -> Object {
        vec![Object::Reference(page_id), Object::Name(b"Fit".to_vec())].into()
    }

    let mut source = Document::with_version("1.4");
    let pages_id = source.new_object_id();
    let page_ids = [200i64, 300, 400]
        .iter()
        .map(|width| {
            source.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), (*width).into(), 100.into()],
            })
        })
        .collect::<Vec<_>>();
    source.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => page_ids.len() as i64,
        },
    );
    let link = source.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
        "Dest" => destination(page_ids[1]),
        "A" => dictionary! {"S" => "GoTo", "D" => destination(page_ids[1])},
    });
    source
        .get_dictionary_mut(page_ids[0])
        .unwrap()
        .set("Annots", vec![Object::Reference(link)]);
    let catalog = source.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    source.trailer.set("Root", catalog);
    let mut source_bytes = Vec::new();
    source.save_to(&mut source_bytes).unwrap();

    for result in [
        extract_browser_pdf_pages(&source_bytes, &[1, 2]).unwrap(),
        delete_browser_pdf_pages(&source_bytes, &[3]).unwrap(),
    ] {
        let output = Document::load_mem(&result.data).unwrap();
        assert_eq!(output.get_pages().len(), 2);
        let first_page = *output.get_pages().get(&1).unwrap();
        let second_page = *output.get_pages().get(&2).unwrap();
        let annots = output
            .get_dictionary(first_page)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        let annotation = output
            .get_dictionary(annots[0].as_reference().unwrap())
            .unwrap();
        assert_eq!(
            annotation.get(b"Dest").unwrap().as_array().unwrap()[0],
            Object::Reference(second_page)
        );
        assert_eq!(
            annotation
                .get(b"A")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"D")
                .unwrap()
                .as_array()
                .unwrap()[0],
            Object::Reference(second_page)
        );
    }
}

#[test]
fn page_subset_operations_detach_removed_and_reorder_retained_destinations() {
    fn destination(page_id: ObjectId) -> Object {
        vec![Object::Reference(page_id), Object::Name(b"Fit".to_vec())].into()
    }

    fn link(page_id: ObjectId) -> Object {
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            "Dest" => destination(page_id),
            "A" => dictionary! {"S" => "GoTo", "D" => destination(page_id)},
        }
        .into()
    }

    fn assert_link_detached(document: &Document, page_id: ObjectId) {
        let annotation_id = document
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .as_reference()
            .unwrap();
        let annotation = document.get_dictionary(annotation_id).unwrap();
        assert!(annotation.get(b"Dest").is_err());
        assert!(annotation.get(b"A").is_err());
    }

    fn assert_link_target(document: &Document, page_id: ObjectId, target: Object) {
        let annotation_id = document
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .as_reference()
            .unwrap();
        let annotation = document.get_dictionary(annotation_id).unwrap();
        assert_eq!(
            annotation.get(b"Dest").unwrap().as_array().unwrap()[0],
            target
        );
        assert_eq!(
            annotation
                .get(b"A")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"D")
                .unwrap()
                .as_array()
                .unwrap()[0],
            target
        );
    }

    let mut source = Document::with_version("1.4");
    let pages_id = source.new_object_id();
    let page_ids = [200i64, 300, 400]
        .iter()
        .map(|width| {
            source.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), (*width).into(), 100.into()],
            })
        })
        .collect::<Vec<_>>();
    source.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => page_ids.len() as i64,
        },
    );
    let first_link = source.add_object(link(page_ids[2]));
    let self_link = source.add_object(link(page_ids[1]));
    let third_link = source.add_object(link(page_ids[0]));
    source
        .get_dictionary_mut(page_ids[0])
        .unwrap()
        .set("Annots", vec![Object::Reference(first_link)]);
    source
        .get_dictionary_mut(page_ids[1])
        .unwrap()
        .set("Annots", vec![Object::Reference(self_link)]);
    source
        .get_dictionary_mut(page_ids[2])
        .unwrap()
        .set("Annots", vec![Object::Reference(third_link)]);
    let catalog = source.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    source.trailer.set("Root", catalog);
    let mut source_bytes = Vec::new();
    source.save_to(&mut source_bytes).unwrap();

    for result in [
        extract_browser_pdf_pages(&source_bytes, &[1, 2]).unwrap(),
        delete_browser_pdf_pages(&source_bytes, &[3]).unwrap(),
    ] {
        let output = Document::load_mem(&result.data).unwrap();
        let pages = output.get_pages();
        assert_eq!(result.page_count, 2);
        assert_link_detached(&output, *pages.get(&1).unwrap());
        assert_link_target(
            &output,
            *pages.get(&2).unwrap(),
            Object::Reference(*pages.get(&2).unwrap()),
        );
        assert_eq!(
            output
                .objects
                .values()
                .filter(|object| {
                    object
                        .as_dict()
                        .ok()
                        .and_then(|dictionary| dictionary.get(b"Type").ok())
                        .and_then(|value| value.as_name().ok())
                        == Some(b"Page")
                })
                .count(),
            2
        );
    }

    let result = reorder_browser_pdf_pages(&source_bytes, &[3, 2, 1]).unwrap();
    let output = Document::load_mem(&result.data).unwrap();
    let pages = output.get_pages();
    assert_eq!(result.page_count, 3);
    assert_link_target(
        &output,
        *pages.get(&1).unwrap(),
        Object::Reference(*pages.get(&3).unwrap()),
    );
    assert_link_target(
        &output,
        *pages.get(&2).unwrap(),
        Object::Reference(*pages.get(&2).unwrap()),
    );
    assert_link_target(
        &output,
        *pages.get(&3).unwrap(),
        Object::Reference(*pages.get(&1).unwrap()),
    );
}

#[test]
fn browser_page_labels_accept_flat_indirect_nums() {
    let mut source = Document::with_version("1.4");
    let pages_id = source.new_object_id();
    let page_ids = (0..3)
        .map(|_| {
            source.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            })
        })
        .collect::<Vec<_>>();
    source.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => page_ids.len() as i64,
        },
    );
    let nums = source.add_object(vec![
        Object::Integer(0),
        dictionary! {"S" => "D", "P" => lopdf::text_string("front-")}.into(),
        Object::Integer(2),
        dictionary! {"S" => "R", "St" => 4}.into(),
    ]);
    let page_labels = source.add_object(dictionary! {"Nums" => nums});
    let catalog = source.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "PageLabels" => page_labels,
    });
    source.trailer.set("Root", catalog);

    let mut source_bytes = Vec::new();
    source.save_to(&mut source_bytes).unwrap();
    let result = delete_browser_pdf_pages(&source_bytes, &[2]).unwrap();
    let output = Document::load_mem(&result.data).unwrap();
    let labels = page_label_texts(&output);

    assert_eq!(labels, ["front-1", "IV"]);
}

#[test]
fn reorders_pages_by_cloning_selected_page_tree() {
    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let first_page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 200.into()],
    });
    let second_page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()],
    });
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![
                Object::Reference(first_page_id),
                Object::Reference(second_page_id),
            ],
            "Count" => 2,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();

    let result = reorder_browser_pdf_pages(&bytes, &[2, 1]).unwrap();
    let reordered = Document::load_mem(&result.data).unwrap();
    let pages = reordered.get_pages();

    assert_eq!(result.page_count, 2);
    assert_eq!(
        resolve_inherited_box(&reordered, *pages.get(&1).unwrap(), b"MediaBox")
            .unwrap()
            .width(),
        300.0,
    );
    assert_eq!(
        resolve_inherited_box(&reordered, *pages.get(&2).unwrap(), b"MediaBox")
            .unwrap()
            .width(),
        100.0,
    );
}

#[test]
fn rejects_delete_all_browser_pages() {
    let (mut document, _) = create_test_document();
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();

    let error = match delete_browser_pdf_pages(&bytes, &[1]) {
        Ok(_) => panic!("delete-all should be rejected"),
        Err(error) => error.to_string(),
    };

    assert!(error.contains("cannot delete every page"));
}

#[test]
fn reorder_preserves_catalog_and_info_metadata() {
    let (mut document, first_page_id) = create_test_document();
    let pages_id = document
        .catalog()
        .unwrap()
        .get(b"Pages")
        .unwrap()
        .as_reference()
        .unwrap();
    let second_page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 100.into()],
    });
    let pages = document.get_dictionary_mut(pages_id).unwrap();
    pages.set(
        "Kids",
        vec![
            Object::Reference(first_page_id),
            Object::Reference(second_page_id),
        ],
    );
    pages.set("Count", 2);

    let info_id = document.add_object(dictionary! {
        "Title" => Object::string_literal("Preserved title"),
        "Author" => Object::string_literal("EVB"),
    });
    document.trailer.set("Info", info_id);
    let catalog_id = document.root_id().unwrap();
    let catalog = document.get_dictionary_mut(catalog_id).unwrap();
    catalog.set("PageMode", Object::Name(b"UseOutlines".to_vec()));
    catalog.set("PageLayout", Object::Name(b"TwoColumnLeft".to_vec()));
    catalog.set("Lang", Object::string_literal("en-US"));
    catalog.set("OpenAction", Object::Reference(second_page_id));

    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();

    let result = reorder_browser_pdf_pages(&bytes, &[2, 1]).unwrap();
    let reordered = Document::load_mem(&result.data).unwrap();
    let reordered_pages = reordered.get_pages();
    let catalog = reordered.catalog().unwrap();
    let info_id = reordered
        .trailer
        .get(b"Info")
        .unwrap()
        .as_reference()
        .unwrap();
    let info = reordered.get_dictionary(info_id).unwrap();

    assert_eq!(
        catalog.get(b"PageMode").unwrap().as_name().unwrap(),
        b"UseOutlines"
    );
    assert_eq!(
        catalog.get(b"PageLayout").unwrap().as_name().unwrap(),
        b"TwoColumnLeft"
    );
    assert_eq!(
        pdf_string_to_text(catalog.get(b"Lang").unwrap()).unwrap(),
        "en-US"
    );
    assert_eq!(
        catalog.get(b"OpenAction").unwrap().as_reference().unwrap(),
        *reordered_pages.get(&1).unwrap()
    );
    assert_eq!(
        pdf_string_to_text(info.get(b"Title").unwrap()).unwrap(),
        "Preserved title"
    );
    assert_eq!(
        pdf_string_to_text(info.get(b"Author").unwrap()).unwrap(),
        "EVB"
    );
}

#[test]
fn inserts_pages_between_destination_pages() {
    fn destination(page_id: ObjectId) -> Object {
        vec![Object::Reference(page_id), Object::Name(b"Fit".to_vec())].into()
    }

    fn link(page_id: ObjectId) -> Object {
        dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            "Dest" => destination(page_id),
            "A" => dictionary! {"S" => "GoTo", "D" => destination(page_id)},
        }
        .into()
    }

    fn assert_link_target(document: &Document, page_id: ObjectId, target_id: ObjectId) {
        let annotation_id = document
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .as_reference()
            .unwrap();
        let annotation = document.get_dictionary(annotation_id).unwrap();
        assert_eq!(
            annotation.get(b"Dest").unwrap().as_array().unwrap()[0]
                .as_reference()
                .unwrap(),
            target_id
        );
        assert_eq!(
            annotation
                .get(b"A")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"D")
                .unwrap()
                .as_array()
                .unwrap()[0]
                .as_reference()
                .unwrap(),
            target_id
        );
    }

    let (mut destination, _) = create_test_document();
    let second_destination_page = destination.add_object(dictionary! {
        "Type" => "Page",
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 100.into()],
    });
    let destination_pages_id = destination
        .catalog()
        .unwrap()
        .get(b"Pages")
        .unwrap()
        .as_reference()
        .unwrap();
    destination
        .get_dictionary_mut(second_destination_page)
        .unwrap()
        .set("Parent", destination_pages_id);
    let first_destination_page = *destination.get_pages().get(&1).unwrap();
    let destination_pages = destination
        .get_dictionary_mut(destination_pages_id)
        .unwrap();
    destination_pages.set(
        "Kids",
        vec![
            Object::Reference(first_destination_page),
            Object::Reference(second_destination_page),
        ],
    );
    destination_pages.set("Count", 2);
    let destination_link = destination.add_object(link(second_destination_page));
    destination
        .get_dictionary_mut(first_destination_page)
        .unwrap()
        .set("Annots", vec![Object::Reference(destination_link)]);
    let mut destination_bytes = Vec::new();
    destination.save_to(&mut destination_bytes).unwrap();

    let (mut insertion, insertion_page_id) = create_test_document();
    let second_insertion_page = insertion.add_object(dictionary! {
        "Type" => "Page",
        "MediaBox" => vec![0.into(), 0.into(), 600.into(), 100.into()],
        "Parent" => insertion.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap(),
    });
    let insertion_pages_id = insertion
        .catalog()
        .unwrap()
        .get(b"Pages")
        .unwrap()
        .as_reference()
        .unwrap();
    insertion
        .get_dictionary_mut(insertion_pages_id)
        .unwrap()
        .set(
            "Kids",
            vec![
                Object::Reference(insertion_page_id),
                Object::Reference(second_insertion_page),
            ],
        );
    insertion
        .get_dictionary_mut(insertion_pages_id)
        .unwrap()
        .set("Count", 2);
    insertion
        .get_dictionary_mut(insertion_page_id)
        .unwrap()
        .set("MediaBox", vec![0.into(), 0.into(), 500.into(), 100.into()]);
    let insertion_link = insertion.add_object(link(second_insertion_page));
    insertion
        .get_dictionary_mut(insertion_page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(insertion_link)]);
    assert_eq!(first_destination_page, insertion_page_id);
    assert_eq!(second_destination_page, second_insertion_page);
    let mut insertion_bytes = Vec::new();
    insertion.save_to(&mut insertion_bytes).unwrap();

    let result = insert_browser_pdf_pages(&destination_bytes, &insertion_bytes, 1).unwrap();
    let inserted = Document::load_mem(&result.data).unwrap();
    let pages = inserted.get_pages();

    assert_eq!(result.page_count, 4);
    assert_eq!(
        resolve_inherited_box(&inserted, *pages.get(&1).unwrap(), b"MediaBox")
            .unwrap()
            .width(),
        200.0,
    );
    assert_eq!(
        resolve_inherited_box(&inserted, *pages.get(&2).unwrap(), b"MediaBox")
            .unwrap()
            .width(),
        500.0,
    );
    assert_eq!(
        resolve_inherited_box(&inserted, *pages.get(&3).unwrap(), b"MediaBox")
            .unwrap()
            .width(),
        600.0,
    );
    assert_eq!(
        resolve_inherited_box(&inserted, *pages.get(&4).unwrap(), b"MediaBox")
            .unwrap()
            .width(),
        300.0,
    );
    assert_link_target(&inserted, *pages.get(&1).unwrap(), *pages.get(&4).unwrap());
    assert_link_target(&inserted, *pages.get(&2).unwrap(), *pages.get(&3).unwrap());
}

#[test]
fn reports_effective_geometry_for_inherited_crop_box() {
    let (mut document, page_id) = create_test_document();
    let pages_id = document
        .catalog()
        .unwrap()
        .get(b"Pages")
        .unwrap()
        .as_reference()
        .unwrap();
    document
        .get_dictionary_mut(pages_id)
        .unwrap()
        .set("CropBox", vec![20.into(), 10.into(), 180.into(), 90.into()]);
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Rotate", 90);
    let geometry = get_browser_page_geometry(&document, 1).unwrap();

    assert_eq!(geometry.media_box.width(), 200.0);
    assert_eq!(geometry.media_box.height(), 100.0);
    assert_eq!(geometry.crop_box.unwrap().width(), 160.0);
    assert_eq!(geometry.crop_box.unwrap().height(), 80.0);
    assert_eq!(geometry.rotation, 90);
}

#[test]
fn browser_page_rewrites_keep_page_numbers_for_an_empty_label_tree() {
    for empty_tree in [
        dictionary! {"Nums" => Vec::<Object>::new()},
        dictionary! {"Kids" => Vec::<Object>::new()},
    ] {
        let mut source = Document::with_version("1.4");
        let pages_id = source.new_object_id();
        let page_ids = (0..3)
            .map(|_| {
                source.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
                })
            })
            .collect::<Vec<_>>();
        source.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
                "Count" => page_ids.len() as i64,
            },
        );
        let catalog = source.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "PageLabels" => empty_tree,
        });
        source.trailer.set("Root", catalog);
        let mut source_bytes = Vec::new();
        source.save_to(&mut source_bytes).unwrap();

        let result = delete_browser_pdf_pages(&source_bytes, &[2]).unwrap();
        let output = Document::load_mem(&result.data).unwrap();
        let labels = page_label_texts(&output);
        assert_eq!(labels, ["1", "3"]);
    }
}

#[test]
fn browser_page_rewrites_keep_a_long_flat_outline() {
    const BOOKMARKS: usize = 20_000;
    let mut source = Document::with_version("1.4");
    let pages_id = source.new_object_id();
    let page_ids = (0..2)
        .map(|_| {
            source.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            })
        })
        .collect::<Vec<_>>();
    source.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => page_ids.len() as i64,
        },
    );
    let outlines_id = source.new_object_id();
    let bookmark_ids = (0..BOOKMARKS)
        .map(|_| source.new_object_id())
        .collect::<Vec<_>>();
    for (index, id) in bookmark_ids.iter().copied().enumerate() {
        let mut bookmark = dictionary! {
            "Title" => lopdf::text_string(&format!("Section {index}")),
            "Parent" => outlines_id,
            "Dest" => vec![Object::Reference(page_ids[0]), "Fit".into()],
        };
        if index > 0 {
            bookmark.set("Prev", bookmark_ids[index - 1]);
        }
        if index + 1 < BOOKMARKS {
            bookmark.set("Next", bookmark_ids[index + 1]);
        }
        source.set_object(id, bookmark);
    }
    source.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => bookmark_ids[0],
            "Last" => bookmark_ids[BOOKMARKS - 1],
            "Count" => BOOKMARKS as i64,
        },
    );
    let catalog = source.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => outlines_id,
    });
    source.trailer.set("Root", catalog);
    let mut source_bytes = Vec::new();
    source.save_to(&mut source_bytes).unwrap();

    let result = delete_browser_pdf_pages(&source_bytes, &[2]).unwrap();
    let output = Document::load_mem(&result.data).unwrap();
    let outlines = resolve_dictionary_object(
        &output,
        output.catalog().unwrap().get(b"Outlines").unwrap(),
        "Outlines",
    )
    .unwrap();
    let mut count = 0;
    let mut cursor = outlines.get(b"First").ok().cloned();
    while let Some(Object::Reference(id)) = cursor {
        count += 1;
        cursor = output
            .get_dictionary(id)
            .unwrap()
            .get(b"Next")
            .ok()
            .cloned();
    }
    assert_eq!(count, BOOKMARKS);
}

#[test]
fn browser_subsets_prune_removed_form_values_and_rebuild_shared_widget_membership() {
    fn decoded_strings(object: &Object, values: &mut Vec<String>) {
        match object {
            Object::String(_, _) => values.push(pdf_string_to_text(object).unwrap()),
            Object::Array(items) => {
                for item in items {
                    decoded_strings(item, values);
                }
            }
            Object::Dictionary(dict) => {
                for (_, value) in dict {
                    decoded_strings(value, values);
                }
            }
            Object::Stream(stream) => {
                for (_, value) in &stream.dict {
                    decoded_strings(value, values);
                }
            }
            _ => {}
        }
    }
    let input = include_bytes!("../../../../tests/fixtures/electron/pdf-preservation/forms.pdf");
    for result in [
        delete_browser_pdf_pages(input, &[2]).unwrap(),
        extract_browser_pdf_pages(input, &[1]).unwrap(),
    ] {
        let output = Document::load_mem(&result.data).unwrap();
        assert_eq!(output.get_pages().len(), 1);
        let mut values = Vec::new();
        for object in output.objects.values() {
            decoded_strings(object, &mut values);
        }
        assert!(values.contains(&"VISIBLE".to_string()));
        assert!(!values.contains(&"REMOVED-SECRET".to_string()));
        assert!(!values.contains(&"removed".to_string()));
        let form = output
            .resolved(output.catalog().unwrap().get(b"AcroForm").unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        assert_eq!(
            output
                .resolved(form.get(b"Fields").unwrap())
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
    let shared =
        include_bytes!("../../../../tests/fixtures/electron/pdf-preservation/shared-field.pdf");
    for (result, count) in [
        (extract_browser_pdf_pages(shared, &[1]).unwrap(), 1),
        (delete_browser_pdf_pages(shared, &[2]).unwrap(), 1),
        (reorder_browser_pdf_pages(shared, &[2, 1]).unwrap(), 2),
    ] {
        let output = Document::load_mem(&result.data).unwrap();
        let form = output
            .resolved(output.catalog().unwrap().get(b"AcroForm").unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        let roots = output
            .resolved(form.get(b"Fields").unwrap())
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(roots.len(), 1);
        let parent = roots[0].as_reference().unwrap();
        let field = output.get_dictionary(parent).unwrap();
        let kids = field.get(b"Kids").unwrap().as_array().unwrap();
        assert_eq!(kids.len(), count);
        assert!(field.has(b"V"));
        for kid in kids {
            let widget = output.get_dictionary(kid.as_reference().unwrap()).unwrap();
            assert_eq!(
                widget.get(b"Parent").unwrap().as_reference().unwrap(),
                parent
            );
            let page = widget.get(b"P").unwrap().as_reference().unwrap();
            assert!(output.get_pages().values().any(|id| *id == page));
            let annots = output
                .resolved(output.get_dictionary(page).unwrap().get(b"Annots").unwrap())
                .unwrap()
                .as_array()
                .unwrap();
            assert!(annots.contains(kid));
        }
    }
}

#[test]
fn browser_structural_operations_preserve_tagged_page_subsets() {
    let tagged = include_bytes!("../../../../tests/fixtures/electron/pdf-preservation/tagged.pdf");
    let inserted =
        include_bytes!("../../../../tests/fixtures/electron/pdf-preservation/tagged-insert.pdf");
    let (mut ordinary, _) = create_test_document();
    let mut ordinary_bytes = Vec::new();
    ordinary.save_to(&mut ordinary_bytes).unwrap();
    let results = [
        delete_browser_pdf_pages(tagged, &[2]),
        extract_browser_pdf_pages(tagged, &[1]),
        reorder_browser_pdf_pages(tagged, &[2, 1]),
        insert_browser_pdf_pages(tagged, &ordinary_bytes, 1),
        insert_browser_pdf_pages(&ordinary_bytes, inserted, 1),
        insert_browser_pdf_pages(tagged, inserted, 1),
    ];
    for (result, count) in results.into_iter().zip([1, 1, 2, 3, 2, 3]) {
        let result = result.unwrap();
        let output = Document::load_mem(&result.data).unwrap();
        assert_eq!(output.get_pages().len(), count);
        if let Ok(root) = output.catalog().unwrap().get(b"StructTreeRoot") {
            let root = output.resolved(root).unwrap().as_dict().unwrap();
            for kid in root.get(b"K").unwrap().as_array().unwrap() {
                let paragraph = output.resolved(kid).unwrap().as_dict().unwrap();
                let page = paragraph.get(b"Pg").unwrap().as_reference().unwrap();
                assert!(output.get_pages().values().any(|id| *id == page));
            }
        }
    }
    let rotate_page_1 =
        read_native_mutations_bytes(br#"{"pageRotations":[{"pageIndex":0,"angle":90}]}"#).unwrap();
    assert!(append_native_mutations_to_bytes(tagged, &rotate_page_1, "D:20261122000000Z").is_ok());
}

#[test]
fn browser_form_remaps_indirect_values_resources_calculation_order_and_nonwidget_fields() {
    let mut source = Document::load_mem(include_bytes!(
        "../../../../tests/fixtures/electron/pdf-preservation/forms.pdf"
    ))
    .unwrap();
    let form = source
        .resolved(source.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .as_dict()
        .unwrap()
        .clone();
    let mut fields = source
        .resolved(form.get(b"Fields").unwrap())
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    let retained = fields[0].as_reference().unwrap();
    let removed = fields[1].as_reference().unwrap();
    let value = source.add_object(Object::string_literal("INDIRECT-VALUE"));
    let appearance = source.add_object(Object::string_literal("/FormFont 12 Tf 0 g"));
    let font = source.add_object(
        dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
    );
    source.get_dictionary_mut(retained).unwrap().set("V", value);
    let nonwidget = source.add_object(dictionary! { "FT" => "Tx", "T" => Object::string_literal("non-widget"), "V" => Object::string_literal("LEGITIMATE") });
    fields.push(nonwidget.into());
    let mut form = form;
    form.set("Fields", fields);
    form.set("DA", appearance);
    form.set(
        "DR",
        dictionary! { "Font" => dictionary! { "FormFont" => font } },
    );
    form.set(
        "CO",
        vec![Object::Reference(retained), Object::Reference(removed)],
    );
    source.catalog_mut().unwrap().set("AcroForm", form);
    let mut input = Vec::new();
    source.save_to(&mut input).unwrap();
    let result = extract_browser_pdf_pages(&input, &[1]).unwrap();
    let output = Document::load_mem(&result.data).unwrap();
    let form = output
        .resolved(output.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let fields = form.get(b"Fields").unwrap().as_array().unwrap();
    assert_eq!(fields.len(), 2);
    let retained = output.resolved(&fields[0]).unwrap().as_dict().unwrap();
    assert_eq!(
        pdf_string_to_text(output.resolved(retained.get(b"V").unwrap()).unwrap()).unwrap(),
        "INDIRECT-VALUE"
    );
    assert_eq!(
        pdf_string_to_text(output.resolved(form.get(b"DA").unwrap()).unwrap()).unwrap(),
        "/FormFont 12 Tf 0 g"
    );
    let resources = output
        .resolved(form.get(b"DR").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let fonts = output
        .resolved(resources.get(b"Font").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let font = output
        .resolved(fonts.get(b"FormFont").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(
        font.get(b"BaseFont").unwrap().as_name().unwrap(),
        b"Helvetica"
    );
    assert_eq!(
        form.get(b"CO").unwrap().as_array().unwrap(),
        &vec![fields[0].clone()]
    );
    let nonwidget = output.resolved(&fields[1]).unwrap().as_dict().unwrap();
    assert_eq!(
        pdf_string_to_text(nonwidget.get(b"V").unwrap()).unwrap(),
        "LEGITIMATE"
    );
}

#[test]
fn browser_form_keeps_inherited_button_exports_and_indirect_choice_options() {
    let mut shared = Document::load_mem(include_bytes!(
        "../../../../tests/fixtures/electron/pdf-preservation/shared-field.pdf"
    ))
    .unwrap();
    let form = shared
        .resolved(shared.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let parent = form.get(b"Fields").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    let first = shared.add_object(Object::string_literal("FIRST-EXPORT"));
    let second = shared.add_object(Object::string_literal("SECOND-EXPORT"));
    let options = shared.add_object(vec![Object::Reference(first), Object::Reference(second)]);
    let field = shared.get_dictionary_mut(parent).unwrap();
    field.set("FT", "Btn");
    field.set("Opt", options);
    let mut input = Vec::new();
    shared.save_to(&mut input).unwrap();
    let result = extract_browser_pdf_pages(&input, &[1]).unwrap();
    let output = Document::load_mem(&result.data).unwrap();
    let form = output
        .resolved(output.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let field = output
        .resolved(&form.get(b"Fields").unwrap().as_array().unwrap()[0])
        .unwrap()
        .as_dict()
        .unwrap();
    let options = field.get(b"Opt").unwrap().as_array().unwrap();
    assert_eq!(options.len(), 1);
    assert_eq!(
        pdf_string_to_text(output.resolved(&options[0]).unwrap()).unwrap(),
        "FIRST-EXPORT"
    );
    assert_eq!(field.get(b"Kids").unwrap().as_array().unwrap().len(), 1);
    let mut choice = Document::load_mem(include_bytes!(
        "../../../../tests/fixtures/electron/pdf-preservation/forms.pdf"
    ))
    .unwrap();
    let form = choice
        .resolved(choice.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let field_id = form.get(b"Fields").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    let export = choice.add_object(Object::string_literal("A"));
    let label = choice.add_object(Object::string_literal("Alpha"));
    let options = choice.add_object(vec![Object::Array(vec![export.into(), label.into()])]);
    let field = choice.get_dictionary_mut(field_id).unwrap();
    field.set("FT", "Ch");
    field.set("Opt", options);
    let mut input = Vec::new();
    choice.save_to(&mut input).unwrap();
    let result = extract_browser_pdf_pages(&input, &[1]).unwrap();
    let output = Document::load_mem(&result.data).unwrap();
    let form = output
        .resolved(output.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let field = output
        .resolved(&form.get(b"Fields").unwrap().as_array().unwrap()[0])
        .unwrap()
        .as_dict()
        .unwrap();
    let options = output
        .resolved(field.get(b"Opt").unwrap())
        .unwrap()
        .as_array()
        .unwrap();
    let pair = options[0].as_array().unwrap();
    assert_eq!(
        pdf_string_to_text(output.resolved(&pair[0]).unwrap()).unwrap(),
        "A"
    );
    assert_eq!(
        pdf_string_to_text(output.resolved(&pair[1]).unwrap()).unwrap(),
        "Alpha"
    );
}

#[test]
fn browser_form_actions_share_the_published_field_graph_after_page_edits() {
    let mut source = Document::load_mem(include_bytes!(
        "../../../../tests/fixtures/electron/pdf-preservation/shared-field.pdf"
    ))
    .unwrap();
    let mut form = source
        .resolved(source.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .as_dict()
        .unwrap()
        .clone();
    let field = form.get(b"Fields").unwrap().as_array().unwrap()[0].clone();
    form.set("CO", vec![field.clone()]);
    source.catalog_mut().unwrap().set("AcroForm", form);
    let page = source.get_pages()[&1];
    let mut annots = source
        .resolved(source.get_dictionary(page).unwrap().get(b"Annots").unwrap())
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    for kind in ["ResetForm", "SubmitForm"] {
        let action = source.add_object(dictionary! {
            "S" => kind, "Fields" => vec![field.clone()],
            "F" => Object::string_literal("https://example.invalid/form"),
        });
        let link = source.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Link", "P" => page,
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()], "A" => action,
        });
        annots.push(link.into());
    }
    source
        .get_dictionary_mut(page)
        .unwrap()
        .set("Annots", annots);
    let mut input = Vec::new();
    source.save_to(&mut input).unwrap();
    let mut failures = Vec::new();
    for (operation, result, count) in [
        ("delete", delete_browser_pdf_pages(&input, &[2]).unwrap(), 1),
        (
            "extract",
            extract_browser_pdf_pages(&input, &[1]).unwrap(),
            1,
        ),
        (
            "reorder",
            reorder_browser_pdf_pages(&input, &[2, 1]).unwrap(),
            2,
        ),
    ] {
        let output = Document::load_mem(&result.data).unwrap();
        let form = output
            .resolved(output.catalog().unwrap().get(b"AcroForm").unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        let roots = form.get(b"Fields").unwrap().as_array().unwrap();
        assert_eq!(roots.len(), 1);
        let field = roots[0].clone();
        assert_eq!(
            form.get(b"CO").unwrap().as_array().unwrap(),
            &vec![field.clone()]
        );
        let kids = output
            .resolved(&field)
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Kids")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(kids.len(), count);
        let mut widgets = Vec::new();
        let mut actions = 0;
        for page in output.get_pages().values() {
            let annots = output
                .resolved(
                    output
                        .get_dictionary(*page)
                        .unwrap()
                        .get(b"Annots")
                        .unwrap(),
                )
                .unwrap()
                .as_array()
                .unwrap();
            for annot in annots {
                let annotation = output.resolved(annot).unwrap().as_dict().unwrap();
                if annotation.get(b"Subtype").unwrap().as_name().unwrap() == b"Widget" {
                    assert_eq!(annotation.get(b"Parent").unwrap(), &field);
                    widgets.push(annot.clone());
                } else if let Ok(action) = annotation.get(b"A") {
                    let action = output.resolved(action).unwrap().as_dict().unwrap();
                    let target = &action.get(b"Fields").unwrap().as_array().unwrap()[0];
                    if count == 1 && action.get(b"S").unwrap().as_name().unwrap() == b"ResetForm" {
                        let name = output.resolved(&field).unwrap().as_dict().unwrap().get(b"T").unwrap();
                        assert_eq!(pdf_string_to_text(target).unwrap(), pdf_string_to_text(name).unwrap());
                    } else if target != &field {
                        failures.push(format!(
                            "{operation} {} targets {target:?}, active field {field:?}",
                            String::from_utf8_lossy(action.get(b"S").unwrap().as_name().unwrap())
                        ));
                    }
                    actions += 1;
                }
            }
        }
        assert_eq!(actions, 2);
        assert_eq!(widgets.len(), count);
        assert!(kids.iter().all(|kid| widgets.contains(kid)));
        let saved_widgets = output
            .objects
            .values()
            .filter(|object| {
                object
                    .as_dict()
                    .ok()
                    .and_then(|dict| dict.get(b"Subtype").ok())
                    .and_then(|value| value.as_name().ok())
                    == Some(b"Widget")
            })
            .count();
        if saved_widgets != count {
            failures.push(format!(
                "{operation} saved {saved_widgets} widgets, expected {count}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A one-page document with a filled text field named `Answer`, a document
/// script and an attachment.
fn form_document(value: &str) -> Vec<u8> {
    let (mut document, page) = create_test_document();
    let field = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "P" => page,
        "T" => Object::string_literal("Answer"), "V" => Object::string_literal(value),
        "Rect" => vec![10.into(), 10.into(), 150.into(), 40.into()],
    });
    document
        .get_dictionary_mut(page)
        .unwrap()
        .set("Annots", vec![Object::Reference(field)]);
    let script = dictionary! {"S" => "JavaScript", "JS" => Object::string_literal(value)};
    let file = document.add_object(Stream::new(dictionary! {"Type" => "EmbeddedFile"}, value.into()));
    let names = dictionary! {
        "JavaScript" => dictionary! {"Names" => vec![Object::string_literal(value), script.into()]},
        "EmbeddedFiles" => dictionary! {"Names" => vec![
            Object::string_literal(value),
            dictionary! {"Type" => "Filespec", "F" => Object::string_literal(value), "EF" => dictionary! {"F" => file}}.into(),
        ]},
    };
    let catalog = document.catalog_mut().unwrap();
    catalog.set(
        "AcroForm",
        dictionary! {"Fields" => vec![Object::Reference(field)], "DA" => Object::string_literal("/Helv 12 Tf 0 g")},
    );
    catalog.set("Names", names);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

/// The form's top-level fields as (name, value, default appearance), the
/// appearance inherited from the form when the field has none.
fn form_fields(document: &Document) -> Vec<(String, String, String)> {
    let form = document.catalog().unwrap().get(b"AcroForm").unwrap();
    let form = document.dereference(form).unwrap().1.as_dict().unwrap();
    let fields = form.get(b"Fields").unwrap();
    let text = |field: &Dictionary, key: &[u8]| {
        let value = field.get(key).or_else(|_| form.get(key)).unwrap();
        lopdf::decode_text_string(document.dereference(value).unwrap().1).unwrap()
    };
    fields
        .as_array()
        .unwrap()
        .iter()
        .map(|field| {
            let field = document.get_dictionary(field.as_reference().unwrap()).unwrap();
            (text(field, b"T"), text(field, b"V"), text(field, b"DA"))
        })
        .collect()
}

/// The names of a catalog name tree such as /JavaScript or /EmbeddedFiles.
fn catalog_names(document: &Document, tree: &[u8]) -> Vec<String> {
    let Ok(names) = document.catalog().unwrap().get(b"Names") else {
        return Vec::new();
    };
    let names = document.dereference(names).unwrap().1.as_dict().unwrap();
    let Ok(tree) = names.get(tree) else {
        return Vec::new();
    };
    let tree = document.dereference(tree).unwrap().1.as_dict().unwrap();
    tree.get(b"Names")
        .unwrap()
        .as_array()
        .unwrap()
        .chunks_exact(2)
        .map(|pair| lopdf::decode_text_string(&pair[0]).unwrap())
        .collect()
}

/// A one-page document with text fields and form fonts of the given names.
fn named_form_document(names: &[&str], fonts: &[&str]) -> Vec<u8> {
    let (mut document, page) = create_test_document();
    let mut fields = Vec::new();
    for name in names {
        fields.push(Object::Reference(document.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "P" => page,
            "T" => Object::string_literal(*name),
            "Rect" => vec![10.into(), 10.into(), 150.into(), 40.into()],
        })));
    }
    let mut form_fonts = Dictionary::new();
    for font in fonts {
        let id = document.add_object(
            dictionary! {"Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica"},
        );
        form_fonts.set(*font, id);
    }
    document
        .get_dictionary_mut(page)
        .unwrap()
        .set("Annots", fields.clone());
    document.catalog_mut().unwrap().set(
        "AcroForm",
        dictionary! {"Fields" => fields, "DR" => dictionary! {"Font" => form_fonts}},
    );
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

/// The names of a form's top-level fields and of its fonts, in order.
fn form_names(document: &Document) -> (Vec<String>, Vec<String>) {
    let entry = |dictionary: &Dictionary, key: &[u8]| {
        document
            .dereference(dictionary.get(key).unwrap())
            .unwrap()
            .1
            .clone()
    };
    let form = entry(document.catalog().unwrap(), b"AcroForm");
    let form = form.as_dict().unwrap();
    let fields = entry(form, b"Fields");
    let fields = fields.as_array().unwrap().iter().map(|field| {
        let field = document
            .get_dictionary(field.as_reference().unwrap())
            .unwrap();
        lopdf::decode_text_string(field.get(b"T").unwrap()).unwrap()
    });
    let fonts = entry(entry(form, b"DR").as_dict().unwrap(), b"Font");
    let fonts = fonts.as_dict().unwrap().iter();
    let fonts = fonts.map(|(name, _)| String::from_utf8(name.clone()).unwrap());
    (fields.collect(), fonts.collect())
}

#[test]
fn merged_forms_take_the_first_free_suffix_for_each_equal_name() {
    let inputs = [
        named_form_document(&["a", "a+1"], &["F", "F_2"]),
        named_form_document(&["a"], &["F"]),
        named_form_document(&["a", "a+3"], &["F", "F_1"]),
        named_form_document(&["a", "b", "a+3"], &["F", "G", "F_1"]),
    ];
    let inputs = inputs.iter().map(Vec::as_slice).collect::<Vec<_>>();
    let merged = page_structure_bytes(PageStructureEdit::Merge, &inputs).unwrap();
    let (fields, fonts) = form_names(&Document::load_mem(&merged.data).unwrap());
    assert_eq!(
        fields,
        ["a", "a+1", "a+2", "a+3", "a+3+1", "a+4", "b", "a+3+2"]
    );
    assert_eq!(
        fonts,
        ["F", "F_2", "F_1", "F_3", "F_1_1", "F_4", "G", "F_1_2"]
    );
}

#[test]
fn insertion_brings_pages_with_their_fields_and_files_and_leaves_scripts_behind() {
    let target = form_document("target");
    let source = form_document("source");
    let once = insert_browser_pdf_pages(&target, &source, 1).unwrap().data;
    let twice = insert_browser_pdf_pages(&once, &source, 0).unwrap().data;
    let output = Document::load_mem(&twice).unwrap();
    assert_eq!(output.get_pages().len(), 3);
    let field = |name: &str, value: &str| (name.to_string(), value.to_string(), "/Helv 12 Tf 0 g".to_string());
    assert_eq!(
        form_fields(&output),
        [field("Answer", "target"), field("Answer+1", "source"), field("Answer+2", "source")]
    );
    assert!(catalog_names(&output, b"JavaScript").is_empty());
    assert_eq!(catalog_names(&output, b"EmbeddedFiles"), ["source", "source (2)", "target"]);

    // A target without a form takes the fields of the pages it gains.
    let (mut plain, _) = create_test_document();
    let mut plain_bytes = Vec::new();
    plain.save_to(&mut plain_bytes).unwrap();
    let output = insert_browser_pdf_pages(&plain_bytes, &source, 1).unwrap().data;
    let output = Document::load_mem(&output).unwrap();
    assert_eq!(form_fields(&output), [field("Answer", "source")]);
    assert!(catalog_names(&output, b"JavaScript").is_empty());

    // An inserted source whose label tree cannot be read continues the range
    // its pages land in instead of refusing the insert.
    let mut broken = Document::load_mem(&source).unwrap();
    broken.catalog_mut().unwrap().set(
        "PageLabels",
        dictionary! {"Nums" => vec![0.into(), Object::Integer(5)]},
    );
    let mut broken_bytes = Vec::new();
    broken.save_to(&mut broken_bytes).unwrap();
    let output = insert_browser_pdf_pages(&labelled_book_bytes(1, 1, 1), &broken_bytes, 1).unwrap();
    let output = Document::load_mem(&output.data).unwrap();
    assert_eq!(page_label_texts(&output), ["i", "ii", "1", "A-1"]);

    // Delete, extract and reorder keep a document's own form, scripts and
    // attachments.
    let two_pages = insert_browser_pdf_pages(&plain_bytes, &target, 1).unwrap().data;
    for (operation, bytes) in [
        ("delete", delete_browser_pdf_pages(&two_pages, &[1]).unwrap().data),
        ("extract", extract_browser_pdf_pages(&target, &[1]).unwrap().data),
        ("reorder", reorder_browser_pdf_pages(&once, &[2, 1]).unwrap().data),
    ] {
        let output = Document::load_mem(&bytes).unwrap();
        assert_eq!(form_fields(&output)[0].1, "target", "{operation}");
        if operation != "delete" {
            let scripts = if operation == "extract" { vec!["target"] } else { Vec::new() };
            assert_eq!(catalog_names(&output, b"JavaScript"), scripts, "{operation}");
            let files = catalog_names(&output, b"EmbeddedFiles");
            let inserted = (operation == "reorder").then_some("source");
            assert!(files.iter().eq(inserted.iter().chain(["target"].iter())), "{operation}: {files:?}");
        }
    }
}

#[test]
fn insertion_resolves_imported_named_links_before_destination_name_collisions() {
    for action in [false, true] {
        let (mut destination, destination_page) = create_test_document();
        let (mut insertion, insertion_page) = create_test_document();
        for (document, page) in [
            (&mut destination, destination_page),
            (&mut insertion, insertion_page),
        ] {
            document.catalog_mut().unwrap().set("Names", dictionary! {
                "Dests" => dictionary! {"Names" => vec![Object::string_literal("chapter"), Object::Array(vec![Object::Reference(page), "Fit".into()])]},
            });
        }
        let mut link = dictionary! {"Type" => "Annot", "Subtype" => "Link", "P" => insertion_page,
        "Rect" => vec![10.into(), 10.into(), 100.into(), 40.into()]};
        if action {
            link.set(
                "A",
                dictionary! {"S" => "GoTo", "D" => Object::string_literal("chapter")},
            );
        } else {
            link.set("Dest", Object::string_literal("chapter"));
        }
        let link = insertion.add_object(link);
        insertion
            .get_dictionary_mut(insertion_page)
            .unwrap()
            .set("Annots", vec![Object::Reference(link)]);
        let mut original = Vec::new();
        destination.save_to(&mut original).unwrap();
        let mut imported = Vec::new();
        insertion.save_to(&mut imported).unwrap();
        let output = insert_browser_pdf_pages(&original, &imported, 1).unwrap();
        let reopened = Document::load_mem(&output.data).unwrap();
        let pages = reopened.get_pages();
        let link = get_page_annots(&reopened, pages[&2]).unwrap().remove(0);
        let link = reopened.resolved(&link).unwrap().as_dict().unwrap();
        let target = if action {
            reopened
                .resolved(link.get(b"A").unwrap())
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"D")
                .unwrap()
        } else {
            link.get(b"Dest").unwrap()
        };
        let resolved = crate::internal_destinations::resolve_destination(&reopened, target)
            .unwrap()
            .unwrap();
        assert_eq!(
            resolved[0],
            Object::Reference(pages[&2]),
            "imported link must navigate to the inserted page"
        );
        assert_eq!(
            crate::internal_destinations::resolve_destination(
                &reopened,
                &Object::string_literal("chapter")
            )
            .unwrap()
            .unwrap()[0],
            Object::Reference(pages[&1])
        );
    }
}

/// Roman front matter, an arabic body and a prefixed appendix, as qpdf and
/// readers number them.
fn labelled_book_bytes(front: u32, body: u32, appendix: u32) -> Vec<u8> {
    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let page_ids = (0..front + body + appendix)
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
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => page_ids.len() as i64,
        },
    );
    let catalog = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog);
    let range = |start_page, style: &str, prefix: &str| PageLabelRange {
        start_page,
        style: Some(style.to_string()),
        prefix: prefix.to_string(),
        start_number: 1,
    };
    set_page_labels(
        &mut document,
        &PageLabelsMutation {
            total_pages: page_ids.len() as u32,
            ranges: vec![
                range(1, "r", ""),
                range(front + 1, "D", ""),
                range(front + body + 1, "D", "A-"),
            ],
        },
        false,
    )
    .unwrap();
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn page_structure_edits_keep_each_page_label_in_the_fewest_ranges() {
    let book = labelled_book_bytes(2, 3, 2);
    let side = labelled_book_bytes(1, 1, 1);
    let mut unlabelled = Vec::new();
    create_test_document().0.save_to(&mut unlabelled).unwrap();
    let merged = page_structure_bytes(PageStructureEdit::Merge, &[&book, &side])
        .unwrap()
        .data;
    let cases = [
        (
            "delete inside the body",
            delete_browser_pdf_pages(&book, &[4]).unwrap().data,
            vec!["i", "ii", "1", "3", "A-1", "A-2"],
            vec![0, 2, 3, 4],
        ),
        (
            "delete the end of the front matter",
            delete_browser_pdf_pages(&book, &[2]).unwrap().data,
            vec!["i", "1", "2", "3", "A-1", "A-2"],
            vec![0, 1, 4],
        ),
        (
            "reorder",
            reorder_browser_pdf_pages(&book, &[2, 1, 3, 4, 5, 6, 7]).unwrap().data,
            vec!["ii", "i", "1", "2", "3", "A-1", "A-2"],
            vec![0, 1, 2, 5],
        ),
        (
            "extract",
            extract_browser_pdf_pages(&book, &[4, 5, 6]).unwrap().data,
            vec!["2", "3", "A-1"],
            vec![0, 2],
        ),
        (
            "insert into the body",
            insert_browser_pdf_pages(&book, &side, 3).unwrap().data,
            vec!["i", "ii", "1", "i", "1", "A-1", "2", "3", "A-1", "A-2"],
            vec![0, 2, 3, 4, 5, 6, 8],
        ),
        (
            "insert an unlabelled page into the body",
            insert_browser_pdf_pages(&book, &unlabelled, 3).unwrap().data,
            vec!["i", "ii", "1", "2", "3", "4", "A-1", "A-2"],
            vec![0, 2, 6],
        ),
        (
            "merge",
            merged,
            vec!["i", "ii", "1", "2", "3", "A-1", "A-2", "i", "1", "A-1"],
            vec![0, 2, 5, 7, 8, 9],
        ),
    ];
    for (name, bytes, labels, starts) in cases {
        let output = Document::load_mem(&bytes).unwrap();
        assert_eq!(page_label_texts(&output), labels, "{name}");
        assert_eq!(page_label_starts(&output), starts, "{name}");
    }
}

#[test]
fn page_structure_output_verification_catches_writer_faults() {
    let (mut document, page) = create_test_document();
    let content = document.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 20 50 Td (verified page) Tj ET".to_vec(),
    ));
    document
        .get_dictionary_mut(page)
        .unwrap()
        .set("Contents", content);
    let mut input = Vec::new();
    document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    document.save_to(&mut input).unwrap();
    let sources = [SourcePdf::open(input.as_slice(), input.len() as u64).unwrap()];
    let subset = edit_page_structure(PageStructureEdit::extract(&[1]), &sources).unwrap();
    let verify = |bytes: &[u8]| subset.verify(&sources, &bytes, bytes.len() as u64);
    let good = subset.write(&sources, Vec::new()).unwrap();
    verify(&good).unwrap();

    let stream = *subset
        .document
        .objects
        .iter()
        .find(|(_, object)| object.as_stream().is_ok())
        .unwrap()
        .0;
    let shifted = write_document(
        &subset.document,
        |id| {
            subset
                .raw(&sources, id)
                .map(|(source, offset, len)| (source, offset + 1, len))
        },
        |_, _, _| None,
        Vec::new(),
    )
    .unwrap();
    let mut dropped = subset.document.clone();
    dropped.objects.remove(&stream);
    let dropped = write_document(
        &dropped,
        |id| subset.raw(&sources, id),
        |_, _, _| None,
        Vec::new(),
    )
    .unwrap();
    let xref = good.windows(6).position(|window| window == b"\nxref\n").unwrap() + 1;
    let entry = xref + good[xref..].windows(3).position(|w| w == b" n ").unwrap() - 15;
    let mut misplaced = good.clone();
    misplaced[entry + 9] = if misplaced[entry + 9] == b'9' { b'0' } else { misplaced[entry + 9] + 1 };
    let length = format!("/Length {}", subset.raw(&sources, stream).unwrap().2);
    let at = good.windows(length.len()).position(|w| w == length.as_bytes()).unwrap();
    let mut misstated = good.clone();
    misstated[at + length.len() - 1] -= 1;
    let faults = [
        ("a stream copied from a range shifted by one byte", shifted),
        ("an object left out", dropped),
        ("one cross-reference offset off by one", misplaced),
        ("a stream length one byte short", misstated),
        ("a file cut before %%EOF", good[..good.len() - 2].to_vec()),
        ("a file cut inside its cross-reference table", good[..xref + 30].to_vec()),
        ("a file cut in half", good[..good.len() / 2].to_vec()),
    ];
    for (fault, bytes) in faults {
        assert!(verify(&bytes).is_err(), "{fault} was not caught");
    }
}

/// A document of `pages` pages that share a font, saved with its objects
/// packed into object streams.
fn packed_document(pages: u32) -> Vec<u8> {
    let mut document = Document::with_version("1.5");
    let tree = document.new_object_id();
    let font = document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let kids = (0..pages)
        .map(|number| {
            let mut content = Stream::new(
                dictionary! {},
                format!("BT /F1 12 Tf 20 50 Td (Page {number}) Tj ET").into_bytes(),
            );
            content.compress().unwrap();
            let content = document.add_object(content);
            let links = (0..8)
                .map(|link| {
                    document
                        .add_object(dictionary! {
                            "Type" => "Annot", "Subtype" => "Link", "Border" => vec![0.into(); 3],
                            "Rect" => vec![Object::Real(72.125), (link * 20).into(), 300.into(), (link * 20 + 12).into()],
                            "A" => dictionary! {
                                "S" => "URI",
                                "URI" => Object::string_literal(format!("https://example.org/{number}/{link}")),
                            },
                        })
                        .into()
                })
                .collect::<Vec<Object>>();
            document
                .add_object(dictionary! {
                    "Type" => "Page", "Parent" => tree, "Contents" => content, "Annots" => links,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
                })
                .into()
        })
        .collect::<Vec<Object>>();
    document.set_object(
        tree,
        dictionary! { "Type" => "Pages", "Count" => i64::from(pages), "Kids" => kids },
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    document.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    document.save_modern(&mut bytes).unwrap();
    bytes
}

#[test]
fn page_edits_of_a_packed_file_stay_packed() {
    let input = packed_document(200);
    let every_page = (1..=200).collect::<Vec<_>>();
    let split = serde_json::json!({
        "pages": (0..200).map(|index| serde_json::json!({
            "sourcePageIndex": index,
            "rotationQuarterTurns": 0,
            "outputs": [{ "cropRect": { "x": 0, "y": 0, "width": 612, "height": 792 } }],
        })).collect::<Vec<_>>(),
    });
    for (name, output) in [
        ("extract", extract_browser_pdf_pages(&input, &every_page).unwrap().data),
        ("reorder", reorder_browser_pdf_pages(&input, &every_page).unwrap().data),
        ("delete", delete_browser_pdf_pages(&input, &[200]).unwrap().data),
        ("split", split_pages_bytes(&input, split.to_string().as_bytes()).unwrap().data),
    ] {
        assert!(
            output.len() < input.len() * 5 / 4,
            "{name}: {} of {} bytes",
            output.len(),
            input.len()
        );
        let before = Document::load_mem(&input).unwrap();
        let after = Document::load_mem(&output).unwrap();
        for (number, page) in after.get_pages() {
            let source = before.get_pages()[&number];
            assert_eq!(
                after.get_page_content(page),
                before.get_page_content(source),
                "{name}"
            );
            assert_eq!(
                after.get_page_annotations(page).unwrap(),
                before.get_page_annotations(source).unwrap(),
                "{name}"
            );
        }
    }
}

#[test]
fn page_edits_of_a_classic_file_keep_its_table() {
    let (mut document, _) = create_test_document();
    let mut input = Vec::new();
    document.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    document.save_to(&mut input).unwrap();
    let output = extract_browser_pdf_pages(&input, &[1]).unwrap().data;
    assert!(output.windows(6).any(|window| window == b"\nxref\n"));
    assert!(!output.windows(7).any(|window| window == b"/ObjStm"));
}

#[test]
fn packed_page_edit_verification_catches_writer_faults() {
    let input = packed_document(3);
    let sources = [SourcePdf::open(input.as_slice(), input.len() as u64).unwrap()];
    let subset = edit_page_structure(PageStructureEdit::extract(&[1, 3]), &sources).unwrap();
    let verify = |bytes: &[u8]| subset.verify(&sources, &bytes, bytes.len() as u64);
    let good = subset.write(&sources, Vec::new()).unwrap();
    verify(&good).unwrap();

    let write = |document: &Document, shift: u64| {
        write_like_sources(
            document,
            true,
            |id| {
                subset
                    .raw(&sources, id)
                    .map(|(source, offset, len)| (source, offset + shift, len))
            },
            |_, _, _| None,
            Vec::new(),
        )
        .unwrap()
    };
    let without = |stream: bool| {
        let mut document = subset.document.clone();
        let id = *document
            .objects
            .iter()
            .find(|(_, object)| match object {
                Object::Stream(_) => stream,
                Object::Dictionary(dictionary) => !stream && dictionary.has(b"Border"),
                _ => false,
            })
            .unwrap()
            .0;
        document.objects.remove(&id);
        write(&document, 0)
    };
    for (fault, bytes) in [
        ("a stream copied from a range shifted by one byte", write(&subset.document, 1)),
        ("a stream left out", without(true)),
        ("a packed object left out", without(false)),
        ("a file cut before %%EOF", good[..good.len() - 2].to_vec()),
        ("a file cut in half", good[..good.len() / 2].to_vec()),
    ] {
        assert!(verify(&bytes).is_err(), "{fault} was not caught");
    }
}

/// The text of each object stream of `pdf`.
fn unpacked_objects(pdf: &[u8]) -> Vec<Vec<u8>> {
    let position = |bytes: &[u8], name: &[u8]| bytes.windows(name.len()).position(|w| w == name);
    let mut texts = Vec::new();
    let mut rest = pdf;
    while let Some(at) = position(rest, b"/ObjStm") {
        rest = &rest[at..];
        let start = position(rest, b"stream\n").unwrap() + 7;
        let end = position(rest, b"\nendstream").unwrap();
        let stream = Stream::new(dictionary! { "Filter" => "FlateDecode" }, rest[start..end].to_vec());
        texts.push(stream.decompressed_content().unwrap());
        rest = &rest[end..];
    }
    texts
}

#[test]
fn page_edits_split_large_objects_over_object_streams() {
    const MIB: usize = 1024 * 1024;

    // 70 notes would fit into one object stream by number, but fill more than
    // the 64 MiB that a reader decodes of it.
    let mut document = Document::with_version("1.5");
    let tree = document.new_object_id();
    let mut sizes = vec![MIB; 70];
    sizes.push(5 * MIB);
    let notes = sizes
        .iter()
        .map(|size| {
            document
                .add_object(dictionary! {
                    "Type" => "Annot", "Subtype" => "Text",
                    "Rect" => vec![0.into(), 0.into(), 9.into(), 9.into()],
                    "Contents" => Object::string_literal(vec![b'n'; *size]),
                })
                .into()
        })
        .collect::<Vec<Object>>();
    let page = document.add_object(dictionary! {
        "Type" => "Page", "Parent" => tree, "Annots" => notes, "Resources" => dictionary! {},
        "MediaBox" => vec![0.into(), 0.into(), 99.into(), 99.into()],
    });
    document.set_object(
        tree,
        dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] },
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    document.trailer.set("Root", catalog);
    let mut input = Vec::new();
    document.save_to(&mut input).unwrap();

    let output = extract_browser_pdf_pages(&input, &[1]);
    assert!(output.is_ok(), "{:?}", output.err().map(|error| error.to_string()));
    let output = output.unwrap().data;
    let packs = unpacked_objects(&output);
    assert!(packs.len() > 17, "{} object streams", packs.len());
    assert!(packs.iter().all(|pack| pack.len() <= 4 * MIB));
    assert!(output.len() > 5 * MIB, "the largest note is not loose");
    let after = Document::load_mem(&output).unwrap();
    let page = after.get_pages()[&1];
    let kept = after
        .get_page_annotations(page)
        .unwrap()
        .iter()
        .map(|note| note.get(b"Contents").unwrap().as_str().unwrap().len())
        .collect::<Vec<_>>();
    assert_eq!(kept, sizes);
}

/// The real tokens of `bytes` that an `f32` does not print back exactly.
fn long_reals(bytes: &[u8]) -> Vec<String> {
    let mut reals = bytes
        .split(|byte| is_pdf_whitespace(*byte) || is_pdf_delimiter(*byte))
        .filter_map(|token| std::str::from_utf8(token).ok())
        .filter(|token| {
            token.contains('.')
                && token.trim_start_matches(['-', '+']).bytes().all(|b| b.is_ascii_digit() || b == b'.')
                && token
                    .parse::<f32>()
                    .is_ok_and(|value| token.parse::<f64>().ok() != value.to_string().parse().ok())
        })
        .map(str::to_string)
        .collect::<Vec<_>>();
    reals.sort();
    reals.dedup();
    reals
}

#[test]
fn page_structure_edits_keep_unedited_reals_as_their_source_spells_them() {
    for (name, input) in [
        (
            "annotation-decimals",
            include_bytes!("../../tests/fixtures/page-engine/annotation-decimals.pdf").as_slice(),
        ),
        (
            "fax-decimals",
            include_bytes!("../../tests/fixtures/page-engine/fax-decimals.pdf").as_slice(),
        ),
    ] {
        let reals = long_reals(input);
        assert!(!reals.is_empty(), "{name} has no real beyond f32");
        for (edit, output) in [
            ("extract", extract_browser_pdf_pages(input, &[1])),
            ("reorder", reorder_browser_pdf_pages(input, &[1])),
            ("insert", insert_browser_pdf_pages(input, input, 1)),
            ("merge", page_structure_bytes(PageStructureEdit::Merge, &[input, input])),
        ] {
            let written = long_reals(&output.unwrap().data);
            let lost = reals.iter().filter(|real| !written.contains(real)).collect::<Vec<_>>();
            assert!(lost.is_empty(), "{name} {edit} lost {lost:?}");
        }
    }
}

/// A PDF whose objects 1..=n live in object stream n+1, indexed by an xref
/// stream.
fn object_stream_pdf(objects: &[&str]) -> Vec<u8> {
    let (mut header, mut body) = (String::new(), String::new());
    for (index, object) in objects.iter().enumerate() {
        header += &format!("{} {} ", index + 1, body.len());
        body += object;
        body += "\n";
    }
    let count = objects.len() as u32;
    let mut pdf = b"%PDF-1.5\n".to_vec();
    let container = pdf.len() as u32;
    pdf.extend(
        format!(
            "{} 0 obj\n<< /Type /ObjStm /N {count} /First {} /Length {} >>\nstream\n{header}{body}\nendstream\nendobj\n",
            count + 1,
            header.len(),
            header.len() + body.len(),
        )
        .as_bytes(),
    );
    let xref = pdf.len() as u32;
    let mut rows = vec![0, 0, 0, 0, 0, 0xff, 0xff];
    for index in 0..count {
        rows.push(2);
        rows.extend((count + 1).to_be_bytes());
        rows.extend((index as u16).to_be_bytes());
    }
    for offset in [container, xref] {
        rows.push(1);
        rows.extend(offset.to_be_bytes());
        rows.extend([0, 0]);
    }
    pdf.extend(
        format!(
            "{} 0 obj\n<< /Type /XRef /Size {} /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
            count + 2,
            count + 3,
            rows.len(),
        )
        .as_bytes(),
    );
    pdf.extend(rows);
    pdf.extend(format!("\nendstream\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    pdf
}

#[test]
fn page_structure_edits_keep_compressed_and_inherited_reals_as_spelled() {
    let input = object_stream_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /OpenAction [3 0 R /XYZ 0 792.123456789 0] >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 660.0762001524 860.09906019812] >>",
        "<< /Type /Page /Parent 2 0 R /Resources << >> /Annots [4 0 R] >>",
        "% a comment before the object\n<< /Type /Annot /Subtype /Square /Rect [10.123456789 20 30.5 40.987654321] >>",
    ]);
    let output = extract_browser_pdf_pages(&input, &[1]).unwrap();
    assert_eq!(output.page_count, 1);
    assert_eq!(
        long_reals(&unpacked_objects(&output.data).concat()),
        ["10.123456789", "40.987654321", "660.0762001524", "792.123456789", "860.09906019812"]
    );
}

#[test]
fn page_structure_edits_read_the_first_of_duplicate_keys() {
    let input = include_bytes!("../../tests/fixtures/page-engine/duplicate-info-dates.pdf");
    let output = Document::load_mem(&extract_browser_pdf_pages(input, &[1]).unwrap().data).unwrap();
    let info = output.trailer.get(b"Info").unwrap().as_reference().unwrap();
    assert_eq!(
        output.get_dictionary(info).unwrap().get(b"CreationDate").unwrap().as_str().unwrap(),
        b"D:20000101"
    );
}

/// A one-level page tree whose root declares `count` pages over `kids`.
fn page_tree_pdf(count: usize, kids: &[&str], pages: &[(u32, &str)]) -> Vec<u8> {
    let mut objects = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_string()),
        (2, format!("<< /Type /Pages /Count {count} /Kids [{}] >>", kids.join(" "))),
    ];
    objects.extend(pages.iter().map(|(number, page)| (*number, page.to_string())));
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (number, object) in &objects {
        offsets.push((*number, pdf.len()));
        pdf.extend(format!("{number} 0 obj\n{object}\nendobj\n").as_bytes());
    }
    let xref = pdf.len();
    pdf.extend(b"xref\n0 1\n0000000000 65535 f \n");
    for (number, offset) in offsets {
        pdf.extend(format!("{number} 1\n{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend(format!("trailer\n<< /Size 20 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    pdf
}

/// Opens `input` as the app does: a page table refused as `CorruptXref` leads
/// to the repaired copy, which must pass the structure check. The widths tell
/// which pages it has.
fn open_widths(name: &str, input: &[u8]) -> Vec<f64> {
    use crate::structure::{execute, Operation};
    let table = |pdf: &[u8]| crate::read_page_geometry_table(pdf, pdf.len() as u64, false);
    let table = table(input).unwrap_or_else(|error| {
        let code = error.downcast_ref::<NativeError>().map(|error| error.code);
        assert_eq!(code, Some(NativeErrorCode::CorruptXref), "{name}: {error}");
        let mut copy = Vec::new();
        execute(&Operation::ConformanceRepair, &[input], &mut copy)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        execute(&Operation::Check, &[&copy], &mut Vec::new())
            .unwrap_or_else(|error| panic!("{name}: check: {error}"));
        table(&copy).unwrap_or_else(|error| panic!("{name}: repaired: {error}"))
    });
    let table: serde_json::Value = serde_json::from_slice(&table).unwrap();
    let pages = table["pages"].as_array().unwrap();
    pages.iter().map(|page| page["widthPoints"].as_f64().unwrap()).collect()
}

fn replaced(pdf: &[u8], from: &str, to: &str) -> Vec<u8> {
    let at = pdf.windows(from.len()).position(|w| w == from.as_bytes()).unwrap();
    [&pdf[..at], to.as_bytes(), &pdf[at + from.len()..]].concat()
}

const WIDE_71: &str = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 71.5 72] /Resources << >> >>";
const WIDE_72: &str = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72.5 72] /Resources << >> >>";

#[test]
fn a_file_with_a_damaged_index_opens_through_its_repair() {
    let sound = page_tree_pdf(2, &["3 0 R", "4 0 R"], &[(3, WIDE_71), (4, WIDE_72)]);
    let text = String::from_utf8(sound.clone()).unwrap();
    let shifted = |by: usize| {
        let (body, index) = text.split_at(text.find("xref\n0 1").unwrap());
        let index = index
            .lines()
            .map(|line| match line.strip_suffix(" 00000 n ") {
                Some(offset) => format!("{:010} 00000 n \n", offset.parse::<usize>().unwrap() + by),
                None => format!("{line}\n"),
            })
            .collect::<String>();
        format!("{body}{index}").into_bytes()
    };
    let cut = |at: &str| sound[..text.find(at).unwrap()].to_vec();
    let cases = [
        ("a sound file", sound.clone()),
        ("entries one byte off", shifted(1)),
        ("entries twenty bytes off", shifted(20)),
        ("sections numbered from one", replaced(&sound, "\n1 1\n", "\n2 1\n")),
        ("no startxref", cut("startxref")),
        ("cut before the index", cut("xref\n0 1")),
        ("cut in the index", cut("trailer")),
    ];
    for (name, input) in cases {
        assert_eq!(open_widths(name, &input), [71.5, 72.5], "{name}");
    }
    let stream = [cut("xref\n0 1").as_slice(), b"5 0 obj\n<< /Length 900 >>\nstream\n0 0 m"].concat();
    assert_eq!(open_widths("cut in a stream", &stream), [71.5, 72.5]);
}

#[test]
fn a_file_with_a_damaged_page_tree_opens_with_the_pages_it_has() {
    let both = [(3, WIDE_71), (4, WIDE_72)];
    let untyped = WIDE_72.replace("/Type /Page ", "");
    let inner = "<< /Type /Pages /Parent 2 0 R /Count 7 /Kids [4 0 R] >>";
    let kidless = "<< /Type /Pages /Parent 2 0 R /Count 1 /MediaBox [0 0 9 9] >>";
    let looped = "<< /Type /Pages /Parent 2 0 R /Count 1 /Kids [4 0 R 9 0 R] >>";
    let cases = [
        ("a wrong count", page_tree_pdf(5, &["3 0 R", "4 0 R"], &both)),
        ("a missing page", page_tree_pdf(3, &["3 0 R", "9 0 R", "4 0 R"], &both)),
        ("a missing last page", page_tree_pdf(3, &["3 0 R", "4 0 R", "9 0 R"], &both)),
        (
            "a page of no type",
            page_tree_pdf(2, &["3 0 R", "4 0 R"], &[(3, WIDE_71), (4, &untyped)]),
        ),
        ("a page in the tree itself", page_tree_pdf(2, &["3 0 R", WIDE_72], &both[..1])),
        (
            "a wrong inner count",
            page_tree_pdf(2, &["3 0 R", "5 0 R"], &[(3, WIDE_71), (4, WIDE_72), (5, inner)]),
        ),
        (
            "a node without its kids",
            page_tree_pdf(3, &["3 0 R", "5 0 R", "4 0 R"], &[both[0], both[1], (5, kidless)]),
        ),
        (
            "a node inside itself",
            page_tree_pdf(2, &["3 0 R", "9 0 R"], &[(3, WIDE_71), (4, WIDE_72), (9, looped)]),
        ),
    ];
    for (name, input) in cases {
        assert_eq!(open_widths(name, &input), [71.5, 72.5], "{name}");
    }
    // Without an index no reader finds an indirect /Length, so only the file
    // as it is can show the damage in the tree.
    let drawn = WIDE_71.replace("/Resources", "/Contents 5 0 R /Resources");
    let stream = "<< /Length 6 0 R >>\nstream\nq Q\nendstream";
    let objects = [(3, drawn.as_str()), (4, WIDE_72), (5, stream), (6, "3")];
    let indirect = page_tree_pdf(5, &["3 0 R", "4 0 R"], &objects);
    assert_eq!(open_widths("a wrong count beside an indirect length", &indirect), [71.5, 72.5]);
    let twice = page_tree_pdf(3, &["3 0 R", "4 0 R", "3 0 R"], &both);
    assert_eq!(open_widths("a page listed twice", &twice), [71.5, 72.5, 71.5]);
    let shared = page_tree_pdf(2, &["5 0 R", "5 0 R"], &[(4, WIDE_72), (5, inner)]);
    assert_eq!(open_widths("a branch listed twice", &shared), [72.5, 72.5]);
}

#[test]
fn a_repair_tells_whether_pages_may_be_missing() {
    use crate::structure::{execute, Operation};
    let missing = |name: &str, input: &[u8]| {
        execute(&Operation::ConformanceRepair, &[input], &mut Vec::new())
            .unwrap_or_else(|error| panic!("{name}: {error}"))
            .pages_missing
    };
    let both = [(3, WIDE_71), (4, WIDE_72)];
    let sound = page_tree_pdf(2, &["3 0 R", "4 0 R"], &both);
    let text = String::from_utf8(sound.clone()).unwrap();
    let cut = |at: &str| sound[..text.find(at).unwrap()].to_vec();
    let start = text[text.find("startxref\n").unwrap()..].to_owned();
    let open = b"7 0 obj\n<< /Length 900 >>\nstream\n0 0 m";
    let untyped = WIDE_72.replace("/Type /Page ", "");
    let few = "<< /Type /Pages /Parent 2 0 R /Count 0 /Kids [4 0 R] >>";
    let many = "<< /Type /Pages /Parent 2 0 R /Count 7 /Kids [4 0 R] >>";
    let kidless = "<< /Type /Pages /Parent 2 0 R /Count 1 >>";
    let looped = "<< /Type /Pages /Parent 2 0 R /Count 1 /Kids [4 0 R 9 0 R] >>";
    // A later revision adds the second page to an older tree that reads as whole.
    let older = page_tree_pdf(1, &["3 0 R"], &both[..1]);
    let revised = |tree: &str| {
        let end = "trailer\n<< /Size 20 /Root 1 0 R >>\nstartxref\n0\n%%EOF\n";
        [older.as_slice(), tree.as_bytes(), b"xref\n0 0\n", end.as_bytes()].concat()
    };
    let newer = format!("2 0 obj\n<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] >>\nendobj\n4 0 obj\n{WIDE_72}\nendobj\n");
    let lost_header = newer.replace("obj\n<<", "o\u{0}j\n<<");
    let lost_end = newer.replace("endobj", "endo\u{0}j");
    let unreadable = "7 0 obj\n<< /Kids <3 0 R] >>\nendobj\n";
    let zeros = "\u{0}".repeat(newer.len());
    let without_index = |pdf: Vec<u8>| {
        let at = pdf.windows(9).rposition(|w| w == b"startxref").unwrap();
        [&pdf[..at], b"startxref\n0\n%%EOF\n"].concat()
    };
    // The second page is packed in an object stream that says it has `count` members.
    let packed = |count: usize, tree: &[&str]| {
        let member = format!("4 0 {WIDE_72}");
        let stream = format!(
            "<< /Type /ObjStm /N {count} /First 4 /Length {} >>\nstream\n{member}\nendstream",
            member.len()
        );
        let whole = page_tree_pdf(tree.len(), tree, &[both[0], (5, &stream)]);
        without_index(whole)
    };
    let cases = [
        ("a readable later tree", false, revised(&newer)),
        ("a later tree without its header", true, revised(&lost_header)),
        ("a later tree without its end", true, revised(&lost_end)),
        ("a later object that does not parse", true, revised(unreadable)),
        ("a later tree read as zeros", true, revised(&zeros)),
        ("a page outside the tree", true, without_index(page_tree_pdf(1, &["3 0 R"], &both))),
        ("a packed page", false, packed(1, &["3 0 R", "4 0 R"])),
        ("a packed object that is not there", true, packed(2, &["3 0 R", "4 0 R"])),
        ("an object that names a missing one", true, without_index(page_tree_pdf(1, &["3 0 R"], &[(3, &WIDE_71.replace("/Resources", "/Contents 9 0 R /Resources"))]))),
        ("a sound file", false, sound.clone()),
        ("a wrong startxref", false, replaced(&sound, &start, "startxref\n0\n%%EOF\n")),
        ("no startxref", true, cut("startxref")),
        ("cut in the index", true, cut("trailer")),
        ("cut before the index", true, cut("xref\n0 1")),
        ("cut in an object", true, [cut("xref\n0 1").as_slice(), open].concat()),
        ("cut in a later revision", true, [sound.as_slice(), b"2 0 obj\n<< /Type /Pages /Count 3"].concat()),
        ("a page of no type", false, page_tree_pdf(2, &["3 0 R", "4 0 R"], &[both[0], (4, &untyped)])),
        ("a page listed twice", false, page_tree_pdf(3, &["3 0 R", "4 0 R", "3 0 R"], &both)),
        ("a low count", true, page_tree_pdf(1, &["3 0 R", "4 0 R"], &both)),
        ("a low inner count", true, page_tree_pdf(2, &["3 0 R", "5 0 R"], &[both[0], both[1], (5, few)])),
        ("a node inside itself", true, page_tree_pdf(2, &["3 0 R", "9 0 R"], &[both[0], both[1], (9, looped)])),
        ("a high count", true, page_tree_pdf(5, &["3 0 R", "4 0 R"], &both)),
        ("a high inner count", true, page_tree_pdf(2, &["3 0 R", "5 0 R"], &[both[0], both[1], (5, many)])),
        ("a missing page", true, page_tree_pdf(2, &["3 0 R", "9 0 R", "4 0 R"], &both)),
        ("a node without its kids", true, page_tree_pdf(2, &["3 0 R", "5 0 R", "4 0 R"], &[both[0], both[1], (5, kidless)])),
    ];
    for (name, expected, input) in cases {
        assert_eq!(missing(name, &input), expected, "{name}");
    }
}

#[test]
fn a_repair_refuses_ciphertext_whose_trailer_is_lost_and_a_file_of_no_pages() {
    use crate::structure::{execute, Operation};
    let refused =
        |input: &[u8]| execute(&Operation::ConformanceRepair, &[input], &mut Vec::new()).is_err();
    let security = "<< /Filter /Standard /V 1 /R 2 /O (o) /U (u) /P -4 >>";
    let sealed = page_tree_pdf(1, &["3 0 R"], &[(3, WIDE_71), (5, security)]);
    let cut = sealed.windows(8).position(|w| w == b"xref\n0 1").unwrap();
    assert!(refused(&sealed[..cut]));
    assert!(refused(&page_tree_pdf(1, &["9 0 R"], &[])));
}

#[test]
fn page_edits_refuse_a_damaged_page_tree() {
    const PAGE: &str = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << >> >>";
    const NODE: &str = "<< /Type /Pages /Parent 2 0 R /Count 1 /Kids [5 0 R] >>";
    let cases = [
        (
            // Its first page is cited as generation 1, which the newest
            // revision has replaced.
            "a stale generation",
            include_bytes!("../../tests/fixtures/page-engine/generation-collision.pdf").to_vec(),
        ),
        ("a missing leaf", page_tree_pdf(2, &["3 0 R", "9 0 R"], &[(3, PAGE)])),
        ("a repeated leaf", page_tree_pdf(2, &["3 0 R", "3 0 R"], &[(3, PAGE)])),
        ("a wrong root count", page_tree_pdf(3, &["3 0 R", "4 0 R"], &[(3, PAGE), (4, PAGE)])),
        (
            "a wrong inner count",
            page_tree_pdf(
                2,
                &["4 0 R", "3 0 R"],
                &[(3, PAGE), (4, "<< /Type /Pages /Parent 2 0 R /Count 0 /Kids [5 0 R] >>"), (5, PAGE)],
            ),
        ),
        (
            "a leaf of no type",
            page_tree_pdf(2, &["3 0 R", "4 0 R"], &[(3, PAGE), (4, "<< /Parent 2 0 R >>")]),
        ),
    ];
    let rotate_page_1 =
        read_native_mutations_bytes(br#"{"pageRotations":[{"pageIndex":0,"angle":90}]}"#).unwrap();
    // A structure edit and a geometry edit refuse alike, so the recovery,
    // which repairs only `CorruptXref`, never edits around the damage.
    for (name, input) in cases {
        for result in [
            delete_browser_pdf_pages(&input, &[1]).map(drop),
            append_native_mutations_to_bytes(&input, &rotate_page_1, "D:20261122000000Z").map(drop),
            // What a rotation reads of the file before its indexed load.
            validate_page_tree_source(input.as_slice(), input.len() as u64),
        ] {
            let error = result.err().unwrap_or_else(|| panic!("{name}"));
            let error = error.downcast_ref::<NativeError>().unwrap();
            assert_eq!(error.code, NativeErrorCode::InvalidRequest, "{name}");
            assert!(error.message.starts_with("The page tree is damaged"), "{name}: {}", error.message);
        }
    }
    // An annotation save numbers pages through the tree's first and last
    // leaves, so a stale or missing one refuses as damage rather than as a
    // missing object.
    let note = read_native_mutations_bytes(
        br#"{"notes":[{"pageIndex":0,"stableKey":"tree-note","text":"note","author":null,"color":null,"createdAt":null,"markerRect":{"left":0.2,"top":0.2,"width":0.1,"height":0.1}}]}"#,
    )
    .unwrap();
    for input in [
        include_bytes!("../../tests/fixtures/page-engine/generation-collision.pdf").to_vec(),
        page_tree_pdf(2, &["3 0 R", "9 0 R"], &[(3, PAGE)]),
    ] {
        let error = append_native_mutations_to_bytes(&input, &note, "D:20261122000000Z")
            .err()
            .unwrap();
        let error = error.downcast_ref::<NativeError>().unwrap();
        assert_eq!(error.code, NativeErrorCode::InvalidRequest);
        assert!(error.message.starts_with("The page tree is damaged"), "{}", error.message);
    }
    let sound = page_tree_pdf(2, &["4 0 R", "3 0 R"], &[(3, PAGE), (4, NODE), (5, PAGE)]);
    assert_eq!(delete_browser_pdf_pages(&sound, &[1]).unwrap().page_count, 1);
    assert_eq!(
        append_native_mutations_to_bytes(&sound, &rotate_page_1, "D:20261122000000Z")
            .unwrap()
            .page_count,
        2
    );
    validate_page_tree_source(sound.as_slice(), sound.len() as u64).unwrap();
}

#[test]
fn page_structure_edits_keep_a_widget_pages_share_as_one_field() {
    let input = include_bytes!("../../tests/fixtures/page-engine/shared-widget.pdf");
    let output = Document::load_mem(&delete_browser_pdf_pages(input, &[2]).unwrap().data).unwrap();
    let pages = output.get_pages();
    assert_eq!(pages.len(), 2);
    let form = output.catalog().unwrap().get(b"AcroForm").unwrap();
    let fields = output.dereference(form).unwrap().1.as_dict().unwrap().get(b"Fields").unwrap();
    let [Object::Reference(field)] = fields.as_array().unwrap().as_slice() else {
        panic!("one field expected, got {fields:?}");
    };
    let field_dictionary = output.get_dictionary(*field).unwrap();
    assert_eq!(field_dictionary.get(b"T").unwrap().as_str().unwrap(), b"X");
    assert!(!field_dictionary.has(b"Kids"));
    for page in pages.values() {
        let annots = output.get_dictionary(*page).unwrap().get(b"Annots").unwrap();
        assert_eq!(annots.as_array().unwrap(), &vec![Object::Reference(*field)]);
    }
}

#[test]
fn merging_inputs_without_bookmarks_keeps_the_main_outline_as_written() {
    let appendix = include_bytes!("../../tests/fixtures/page-engine/duplicate-info-dates.pdf");
    let cases: [(&[u8], &[u8], &[u8]); 4] = [
        (
            include_bytes!("../../tests/fixtures/page-engine/outline-padded-title.pdf"),
            b" View ",
            b"/Fit",
        ),
        (
            include_bytes!("../../tests/fixtures/page-engine/outline-title.pdf"),
            b"hello\x11world",
            b"/Fit",
        ),
        (
            include_bytes!("../../tests/fixtures/page-engine/outline-short-xyz.pdf"),
            b"View",
            b"/XYZ 65 705",
        ),
        (
            include_bytes!("../../tests/fixtures/page-engine/outline-null-view.pdf"),
            b"View",
            b"/FitH null",
        ),
    ];
    for (input, title, view) in cases {
        let merged = page_structure_bytes(PageStructureEdit::Merge, &[input, appendix]).unwrap();
        let output = Document::load_mem(&merged.data).unwrap();
        assert_eq!(merged.page_count, 2);
        let outlines = output.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap();
        let first = output.get_dictionary(outlines).unwrap().get(b"First").unwrap();
        let item = output.get_dictionary(first.as_reference().unwrap()).unwrap();
        assert_eq!(item.get(b"Title").unwrap().as_str().unwrap(), title);
        let destination = item.get(b"Dest").unwrap().as_array().unwrap();
        let page = output.get_pages()[&1];
        assert_eq!(destination[0], Object::Reference(page));
        let mut written = Vec::new();
        for value in &destination[1..] {
            written.push(match value {
                Object::Name(name) => format!("/{}", String::from_utf8_lossy(name)),
                Object::Integer(number) => number.to_string(),
                Object::Null => "null".to_string(),
                other => format!("{other:?}"),
            });
        }
        assert_eq!(written.join(" ").as_bytes(), view);
    }
}

/// An AESV2 document that leaves metadata unencrypted, whose catalog holds
/// `metadata` and `extra`: streams with their own Identity crypt filter.
fn identity_crypt_fixture(metadata: Dictionary, extra: Dictionary) -> Vec<u8> {
    use lopdf::encryption::crypt_filters::{Aes128CryptFilter, CryptFilter};
    let mut document = decryption_fixture_document();
    let metadata = document.add_object(Stream::new(metadata, b"<x:xmpmeta/>".to_vec()));
    let extra = document.add_object(Stream::new(extra, b"plain".to_vec()));
    let catalog = document.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let catalog = document.get_dictionary_mut(catalog).unwrap();
    catalog.set("Metadata", metadata);
    catalog.set("Extra", extra);
    let crypt_filters = BTreeMap::from([(
        b"StdCF".to_vec(),
        std::sync::Arc::new(Aes128CryptFilter) as std::sync::Arc<dyn CryptFilter>,
    )]);
    let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V4 {
        document: &document,
        encrypt_metadata: false,
        crypt_filters,
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password: "owner-secret",
        user_password: "",
        permissions: lopdf::Permissions::all(),
    })
    .unwrap();
    document.encrypt(&state).unwrap();
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn streams_with_their_own_identity_crypt_filter_are_kept_as_written() {
    let input = identity_crypt_fixture(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML", "Filter" => vec!["Crypt".into()] },
        dictionary! {
            "Filter" => "Crypt",
            "DecodeParms" => dictionary! { "Type" => "CryptFilterDecodeParms", "Name" => "Identity" },
        },
    );
    for (route, output) in [
        ("page edit", extract_browser_pdf_pages(&input, &[1]).unwrap().data),
        ("unlock", decrypt_browser_pdf_bytes(&input, b"").unwrap().data),
    ] {
        let output = Document::load_mem(&output).unwrap();
        assert!(!output.trailer.has(b"Encrypt"), "{route}");
        let catalog = output.catalog().unwrap();
        for (key, content) in [(b"Metadata".as_slice(), b"<x:xmpmeta/>".as_slice()), (b"Extra", b"plain")] {
            let id = catalog.get(key).unwrap().as_reference().unwrap();
            let stream = output.get_object(id).unwrap().as_stream().unwrap();
            assert!(!stream.dict.has(b"Filter") && !stream.dict.has(b"DecodeParms"), "{route}");
            assert_eq!(stream.content, content, "{route}");
        }
    }
}

#[test]
fn encrypted_streams_with_a_named_crypt_filter_are_refused() {
    let input = include_bytes!("../../tests/fixtures/page-engine/crypt_filters.pdf");
    for (route, result) in [
        ("page edit", extract_browser_pdf_pages(input, &[1]).map(|_| ())),
        ("unlock", decrypt_browser_pdf_bytes(input, b"").map(|_| ())),
    ] {
        let error = result.err().unwrap_or_else(|| panic!("{route} was accepted"));
        let error = error.downcast_ref::<NativeError>().unwrap();
        assert_eq!(error.code, NativeErrorCode::UnsupportedFilter, "{route}");
        assert!(error.message.contains("/Crypt"), "{route}: {}", error.message);
    }
}

/// A PDF of `objects`, numbered from 1, with a classic cross-reference table.
fn numbered_objects_pdf(objects: &[impl AsRef<[u8]>]) -> Vec<u8> {
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n", index + 1).as_bytes());
        pdf.extend_from_slice(body.as_ref());
        pdf.extend(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        pdf.extend(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

fn refusal_code(error: Box<dyn std::error::Error>) -> NativeErrorCode {
    error.downcast_ref::<NativeError>().unwrap().code
}

#[test]
fn a_classic_xref_past_the_object_ceiling_is_too_large_not_damaged() {
    let count = MAX_PDF_OBJECTS + 1;
    let mut pdf = format!("%PDF-1.4\nxref\n0 {count}\n").into_bytes();
    pdf.reserve(count * 20 + 64);
    for _ in 0..count {
        pdf.extend_from_slice(b"0000000000 65535 f \n");
    }
    pdf.extend(b"trailer\n<< /Root 1 0 R >>\nstartxref\n9\n%%EOF\n");
    let error = SourcePdf::open(&pdf[..], pdf.len() as u64).err().unwrap();
    assert_eq!(refusal_code(error), NativeErrorCode::TooLarge);
}

#[test]
fn a_stream_length_taken_from_an_object_stream_earlier_still_bounds_the_stream() {
    // The catalog names the length object last, so it is read, and taken out
    // of its object stream, before the content stream that needs it. The
    // content holds an `endstream`/`endobj` pair, so only its /Length ends it.
    let content = b"%\nendstream\nendobj\n0 0 m 1 1 l S".to_vec();
    let member = format!("{}", content.len());
    let header = "5 0 ";
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = [0usize; 8];
    let mut object = |pdf: &mut Vec<u8>, number: usize, body: &[u8]| {
        offsets[number] = pdf.len();
        pdf.extend(format!("{number} 0 obj\n").as_bytes());
        pdf.extend(body);
        pdf.extend(b"\nendobj\n");
    };
    object(&mut pdf, 1, b"<< /Type /Catalog /Pages 2 0 R /Len 5 0 R >>");
    object(&mut pdf, 2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    object(
        &mut pdf,
        3,
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] /Contents 6 0 R >>",
    );
    let stream = format!("{header}{member}");
    object(
        &mut pdf,
        4,
        format!(
            "<< /Type /ObjStm /N 1 /First {} /Length {} >>\nstream\n{stream}\nendstream",
            header.len(),
            stream.len()
        )
        .as_bytes(),
    );
    object(
        &mut pdf,
        6,
        &[
            b"<< /Length 5 0 R >>\nstream\n".as_slice(),
            &content,
            b"\nendstream",
        ]
        .concat(),
    );
    let xref = pdf.len();
    let mut rows = Vec::new();
    for number in 0..8u32 {
        let (kind, field, generation): (u8, u32, u16) = match number {
            0 => (0, 0, 65535),
            5 => (2, 4, 0),
            7 => (1, xref as u32, 0),
            n => (1, offsets[n as usize] as u32, 0),
        };
        rows.push(kind);
        rows.extend(field.to_be_bytes());
        rows.extend(generation.to_be_bytes());
    }
    pdf.extend(
        format!(
            "7 0 obj\n<< /Type /XRef /Size 8 /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
            rows.len()
        )
        .as_bytes(),
    );
    pdf.extend(&rows);
    pdf.extend(format!("\nendstream\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes());

    let source = SourcePdf::open(&pdf[..], pdf.len() as u64).unwrap();
    // An integer that ends its object stream reads as itself.
    assert_eq!(
        source.document.get_object((5, 0)).unwrap(),
        &Object::Integer(content.len() as i64)
    );
    let (_, _, len) = source.stream_range((6, 0)).unwrap();
    assert_eq!(len, content.len() as u64);
}

#[test]
fn objects_that_together_exceed_the_value_ceiling_are_too_large() {
    const AGGREGATE_CEILING: usize = 20_000_000;
    const ARRAYS: usize = 11;
    // The catalog, pages and page contribute 15, 5 and 8 values. Count each
    // array itself as well, and put the division remainder in the final array.
    let elements = AGGREGATE_CEILING - 28 - ARRAYS;
    let repeated = "0 ".repeat(elements / ARRAYS);
    let array = format!("[{repeated}]");
    let catalog = format!(
        "<< /Type /Catalog /Pages 2 0 R /Bulk [{}] >>",
        (0..ARRAYS)
            .map(|index| format!("{} 0 R ", index + 5))
            .collect::<String>()
    );
    let mut objects = vec![
        catalog.as_bytes(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] >>",
        b"null",
    ];
    objects.extend(std::iter::repeat_n(array.as_bytes(), ARRAYS - 1));
    let final_array = format!("[{repeated}{}]", "0 ".repeat(elements % ARRAYS + 1));
    objects.push(final_array.as_bytes());
    let pdf = numbered_objects_pdf(&objects);
    let error = SourcePdf::open(&pdf[..], pdf.len() as u64).err().unwrap();
    assert!(
        error.to_string().contains("20000000-value ceiling"),
        "{error}"
    );
    assert_eq!(refusal_code(error), NativeErrorCode::TooLarge);
}

#[test]
fn a_page_tree_that_lists_no_page_is_damage_a_rewrite_does_not_repair() {
    let objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [] /Count 3 >>".to_vec(),
    ];
    let pdf = numbered_objects_pdf(&objects);
    let error = SourcePdf::open(&pdf[..], pdf.len() as u64).err().unwrap();
    assert_eq!(refusal_code(error), NativeErrorCode::InvalidRequest);
    // A catalog the index cannot find stays the index's damage.
    let pdf = numbered_objects_pdf(&[b"<< /Type /Pages /Kids [] /Count 0 >>".to_vec()]);
    let error = SourcePdf::open(&pdf[..], pdf.len() as u64).err().unwrap();
    assert_eq!(refusal_code(error), NativeErrorCode::CorruptXref);
}

#[test]
fn an_integer_past_i64_reads_as_a_real_and_preserves_malformed_viewport_admission() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public-malformed-viewport.pdf");
    let bytes = fs::read(&fixture).unwrap();
    let source = SourcePdf::open(&bytes[..], bytes.len() as u64).unwrap();
    assert_eq!(source.document.get_pages().len(), 2);
    let page2 = source.document.get_dictionary((4, 0)).unwrap();
    let media_box = page2.get(b"MediaBox").unwrap().as_array().unwrap();
    assert_eq!(media_box.len(), 4);
    assert!(matches!(media_box[0], Object::Real(value) if value.is_infinite() && value.is_sign_negative()));
}

#[test]
fn annotation_delete_effects_omits_empty_affected_page_indices() {
    let pdf = numbered_objects_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_vec(),
    ]);
    let source = SourcePdf::open(&pdf[..], pdf.len() as u64).unwrap();
    let base = IncrementalDocument::from_document(
        source.document,
        pdf.len() as u64,
        pdf.last().copied(),
    );
    assert!(annotation_delete_effects(&base).unwrap().is_none());
}

/// Writes `objects` as `N 0 obj ... endobj`, returning where each starts.
fn write_objects(bytes: &mut Vec<u8>, objects: &[(u32, String)]) -> Vec<(u32, usize)> {
    objects
        .iter()
        .map(|(number, body)| {
            let at = bytes.len();
            bytes.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
            (*number, at)
        })
        .collect()
}

/// A classic cross-reference section for `entries` (number, offset, in
/// use), each in its own subsection, with its trailer; returns its offset.
fn write_classic_xref(bytes: &mut Vec<u8>, entries: &[(u32, usize, bool)], prev: Option<usize>) -> usize {
    let xref = bytes.len();
    bytes.extend_from_slice(b"xref\n");
    if prev.is_none() {
        bytes.extend_from_slice(b"0 1\n0000000000 65535 f \n");
    }
    for (number, offset, used) in entries {
        let (offset, generation, kind) = match used {
            true => (*offset, 0, 'n'),
            false => (0, 1, 'f'),
        };
        bytes.extend_from_slice(format!("{number} 1\n{offset:010} {generation:05} {kind} \n").as_bytes());
    }
    let prev = prev.map_or(String::new(), |prev| format!(" /Prev {prev}"));
    bytes.extend_from_slice(
        format!("trailer\n<< /Size 10 /Root 1 0 R{prev} >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    xref
}

const SPAN_PAGE_OBJECTS: [(u32, &str); 3] = [
    (1, "<< /Type /Catalog /Pages 2 0 R >>"),
    (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
    (
        3,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents 4 0 R >>",
    ),
];

#[test]
fn repair_never_blanks_a_page_by_reverting_an_indexed_content_stream() {
    use crate::structure::{execute, Operation};

    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut objects = SPAN_PAGE_OBJECTS
        .iter()
        .map(|(n, body)| (*n, body.to_string()))
        .collect::<Vec<_>>();
    objects.extend([
        (
            4,
            "<< /Length 15 >>\nstream\n0 0 50 50 re f\n\nendstream".into(),
        ),
        (9, "<< /Extra true >>".into()),
    ]);
    let offsets = write_objects(&mut pdf, &objects);
    let entries = offsets
        .iter()
        .map(|(n, at)| (*n, *at, true))
        .collect::<Vec<_>>();
    let first = write_classic_xref(&mut pdf, &entries, None);
    let blank = write_objects(
        &mut pdf,
        &[(4, "<< /Length 3 >>\nstream\nq Q\nendstream".into())],
    );
    let second = write_classic_xref(&mut pdf, &[(4, blank[0].1, true)], Some(first));

    // The last revision restores the painted page by selecting the earlier
    // stream. Only the unrelated object 9 has a broken entry.
    let paint = entries[3];
    let wrong = (9, entries[0].1, true);
    let mut healthy = pdf.clone();
    write_classic_xref(&mut healthy, &[paint], Some(second));
    let mut output = Vec::new();
    execute(&Operation::ConformanceRepair, &[&healthy], &mut output).unwrap();
    let copy = Document::load_mem(&output).unwrap();
    assert_eq!(page_content_strings(&copy)[0].trim(), "0 0 50 50 re f");

    let mut damaged = pdf.clone();
    write_classic_xref(&mut damaged, &[paint, wrong], Some(second));
    let note = read_native_mutations_bytes(
        br#"{"notes":[{"pageIndex":0,"stableKey":"note","text":"Keep",
             "markerRect":{"left":0.15,"top":0.25,"width":0.05,"height":0.05}}]}"#,
    )
    .unwrap();
    let edited = append_native_mutations_to_bytes(&damaged, &note, "D:20261226000000Z").unwrap();
    let mut output = Vec::new();
    for input in [&damaged, &edited.data] {
        let error = execute(&Operation::ConformanceRepair, &[input], &mut output).unwrap_err();
        assert_eq!(refusal_code(error), NativeErrorCode::CorruptXref);
        assert!(output.is_empty());
    }

    // An unrelated bad entry alone must not stop a repair that agrees with
    // the selected revision.
    write_classic_xref(&mut pdf, &[wrong], Some(second));
    execute(&Operation::ConformanceRepair, &[&pdf], &mut output).unwrap();
    let copy = Document::load_mem(&output).unwrap();
    assert_eq!(page_content_strings(&copy)[0].trim(), "q Q");
}

/// Revision 1 holds stream 4, whose /Length (object 6) runs through stream
/// 5's endstream, and private stream 5; revision 2 replaces or frees 5.
fn superseded_span_pdf(free: bool) -> Vec<u8> {
    let render = |length: usize| {
        let mut bytes = b"%PDF-1.7\n".to_vec();
        let mut objects = SPAN_PAGE_OBJECTS
            .iter()
            .map(|(number, body)| (*number, body.to_string()))
            .collect::<Vec<_>>();
        objects.extend([
            (4, "<< /Length 6 0 R >>\nstream\nq Q\nendstream".to_string()),
            (5, "<< /Length 20 >>\nstream\nolder private stream\nendstream".to_string()),
            (6, format!("{length:08}")),
        ]);
        let offsets = write_objects(&mut bytes, &objects);
        let xref = write_classic_xref(
            &mut bytes,
            &offsets.iter().map(|(n, at)| (*n, *at, true)).collect::<Vec<_>>(),
            None,
        );
        (bytes, offsets, xref)
    };
    let (_, offsets, _) = render(0);
    let at = |number| offsets.iter().find(|(n, _)| *n == number).unwrap().1;
    let data = at(4) + "4 0 obj\n<< /Length 6 0 R >>\nstream\n".len();
    let five_end = at(5) + "5 0 obj\n<< /Length 20 >>\nstream\nolder private stream".len();
    let (mut bytes, _, xref) = render(five_end - data);
    let replaced = write_objects(&mut bytes, &[(5, "(replaced)".into())]);
    write_classic_xref(&mut bytes, &[(5, replaced[0].1, !free)], Some(xref));
    bytes
}

#[test]
fn a_stream_ends_before_an_object_a_later_revision_superseded_or_freed() {
    for free in [false, true] {
        let pdf = superseded_span_pdf(free);
        let sources = [SourcePdf::open(&pdf[..], pdf.len() as u64).unwrap()];
        let (_, data, len) = sources[0].stream_range((4, 0)).unwrap();
        assert_eq!(len, 3, "free {free}");
        assert_eq!(
            crate::IndirectStreamEnds::new(&pdf)
                .body_len(Some((6, 0)), data)
                .unwrap(),
            3,
            "free {free}"
        );
        let subset = edit_page_structure(PageStructureEdit::extract(&[1]), &sources).unwrap();
        let output = subset.write(&sources, Vec::new()).unwrap();
        subset.verify(&sources, &output.as_slice(), output.len() as u64).unwrap();
        assert!(find_bytes(&output, b"older private stream").is_none(), "free {free}");
        assert!(find_bytes(&output, b"q Q").is_some());
    }
}

#[test]
fn a_stream_ends_before_the_cross_reference_section_that_follows_it() {
    // Revision 2 writes stream 4 right after revision 1's table, then its
    // cross-reference stream, listing 4 and 8, then object 8. Stream 4's
    // /Length, object 6 of revision 1, runs into the cross-reference stream's
    // data, before any object: only the section's start bounds it.
    const HEAD: &str = "4 0 obj\n<< /Length 6 0 R >>\nstream\n";
    const TAIL: &[u8] = b"\nendstream\nendobj\n";
    let render = |length: usize| {
        let mut bytes = b"%PDF-1.7\n".to_vec();
        let mut objects = SPAN_PAGE_OBJECTS
            .iter()
            .map(|(number, body)| (*number, body.to_string()))
            .collect::<Vec<_>>();
        objects.push((6, format!("{length:08}")));
        let offsets = write_objects(&mut bytes, &objects);
        let entries = offsets.iter().map(|(n, at)| (*n, *at, true)).collect::<Vec<_>>();
        let xref = write_classic_xref(&mut bytes, &entries, None);
        let four = write_objects(&mut bytes, &[(4, "<< /Length 6 0 R >>\nstream\nq Q\nendstream".into())])[0].1;
        let section = bytes.len();
        let head = format!(
            "9 0 obj\n<< /Type /XRef /Size 10 /W [1 4 2] /Index [4 1 8 1] /Root 1 0 R /Prev {xref} /Length 14 >>\nstream\n"
        );
        let later = section + head.len() + 14 + TAIL.len();
        bytes.extend_from_slice(head.as_bytes());
        for offset in [four, later] {
            bytes.push(1);
            bytes.extend_from_slice(&(offset as u32).to_be_bytes());
            bytes.extend_from_slice(&[0, 0]);
        }
        let rows_end = bytes.len();
        bytes.extend_from_slice(TAIL);
        write_objects(&mut bytes, &[(8, "(later revision)".into())]);
        bytes.extend_from_slice(format!("startxref\n{section}\n%%EOF\n").as_bytes());
        (bytes, four + HEAD.len(), rows_end)
    };
    let (_, data, rows_end) = render(0);
    let (pdf, _, _) = render(rows_end - data);
    let source = SourcePdf::open(&pdf[..], pdf.len() as u64).unwrap();
    assert_eq!(source.stream_range((4, 0)).unwrap().2, 3);
    let mut ends = crate::IndirectStreamEnds::new(&pdf);
    assert_eq!(ends.body_len(Some((6, 0)), data as u64).unwrap(), 3);
}

fn ws09_two_page_doc() -> (Document, ObjectId, ObjectId, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let content1 = doc.add_object(Stream::new(
        Dictionary::new(),
        b"BT /F1 11 Tf 10 20 Td (FIRST) Tj ET\n".to_vec(),
    ));
    let content2 = doc.add_object(Stream::new(
        Dictionary::new(),
        b"BT /F1 11 Tf 10 20 Td (SECOND) Tj ET\n".to_vec(),
    ));
    let p1 = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => content1,
    });
    let p2 = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 120.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => content2,
    });
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(p1), Object::Reference(p2)],
            "Count" => 2,
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    (doc, catalog_id, p1, p2)
}

fn ws09_save(doc: &mut Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn ws09_split_instructions(pages: &[(usize, f64, f64)]) -> Vec<u8> {
    let entries: Vec<serde_json::Value> = pages
        .iter()
        .map(|&(idx, w, h)| {
            serde_json::json!({
                "sourcePageIndex": idx,
                "rotationQuarterTurns": 0,
                "outputs": [{ "cropRect": { "x": 0.0, "y": 0.0, "width": w, "height": h } }]
            })
        })
        .collect();
    serde_json::to_vec(&serde_json::json!({ "pages": entries })).unwrap()
}

fn ws09_assert_no_null_dest_arrays(doc: &Document) {
    fn walk(doc: &Document, obj: &Object, seen: &mut HashSet<ObjectId>) {
        match obj {
            Object::Reference(id) => {
                if seen.insert(*id) {
                    if let Ok(target) = doc.get_object(*id) {
                        walk(doc, target, seen);
                    }
                }
            }
            Object::Array(items) => {
                if items.len() >= 2
                    && matches!(items[0], Object::Null)
                    && matches!(
                        items[1],
                        Object::Name(ref n)
                            if matches!(
                                n.as_slice(),
                                b"XYZ" | b"Fit" | b"FitH" | b"FitV" | b"FitR" | b"FitB" | b"FitBH" | b"FitBV"
                            )
                    )
                {
                    panic!("Found destination array starting with null: {items:?}");
                }
                for item in items {
                    walk(doc, item, seen);
                }
            }
            Object::Dictionary(dict) => {
                for (_, v) in dict.iter() {
                    walk(doc, v, seen);
                }
            }
            _ => {}
        }
    }
    let root = doc.trailer.get(b"Root").unwrap();
    walk(doc, root, &mut HashSet::new());
}

#[test]
fn ws09b_l30_l31_tolerant_page_labels_and_past_end_drop_across_all_page_ops() {
    let (mut control, _, _, _) = ws09_two_page_doc();
    let control_bytes = ws09_save(&mut control);

    // Six malformed fixtures from T2-06 plus probe/labels-past-end.pdf and an invalid duplicate.
    let cases = [
        (
            "labels-zero",
            vec![0.into(), dictionary! { "S" => "D", "St" => 0 }.into()],
            vec!["1"],
            vec!["1", "2"],
        ),
        (
            "labels-negative-start",
            vec![0.into(), dictionary! { "S" => "D", "St" => -2 }.into()],
            vec!["1"],
            vec!["1", "2"],
        ),
        (
            "labels-real-start",
            vec![0.into(), dictionary! { "S" => "D", "St" => Object::Real(2.5) }.into()],
            vec!["1"],
            vec!["1", "2"],
        ),
        (
            "labels-negative-key",
            vec![
                (-1).into(),
                dictionary! { "S" => "D" }.into(),
                0.into(),
                dictionary! { "P" => Object::string_literal("OK") }.into(),
            ],
            vec!["OK"],
            vec!["OK", "OK"],
        ),
        (
            "labels-out-of-bounds-key",
            vec![
                0.into(),
                dictionary! { "P" => Object::string_literal("Front") }.into(),
                Object::Integer(4_294_967_296),
                dictionary! { "S" => "D" }.into(),
            ],
            vec!["Front"],
            vec!["Front", "Front"],
        ),
        (
            "labels-too-wide",
            vec![
                0.into(),
                dictionary! { "S" => "D", "St" => Object::Integer(4_294_967_296) }.into(),
            ],
            vec!["1"],
            vec!["1", "2"],
        ),
        (
            "labels-past-end",
            vec![
                0.into(),
                dictionary! { "S" => "D" }.into(),
                5.into(),
                dictionary! { "P" => Object::string_literal("Late ") }.into(),
            ],
            vec!["1"],
            vec!["1", "2"],
        ),
        (
            "invalid-duplicate-does-not-replace-valid-sibling",
            vec![
                0.into(),
                dictionary! { "P" => Object::string_literal("Keep") }.into(),
                0.into(),
                dictionary! { "S" => "D", "St" => 0 }.into(),
            ],
            vec!["Keep"],
            vec!["Keep", "Keep"],
        ),
    ];

    let split_all = ws09_split_instructions(&[(0, 200.0, 100.0), (1, 300.0, 120.0)]);
    let split_first = ws09_split_instructions(&[(0, 200.0, 100.0)]);

    for (name, nums, expected_p1, expected_all) in cases {
        let (mut doc, catalog_id, _, _) = ws09_two_page_doc();
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("PageLabels", dictionary! { "Nums" => nums });
        let bytes = ws09_save(&mut doc);

        // Extract page 1
        let extracted = extract_browser_pdf_pages(&bytes, &[1]).unwrap();
        let ext_doc = Document::load_mem(&extracted.data).unwrap();
        assert_eq!(page_label_texts(&ext_doc), expected_p1, "{name} extract");

        // Delete page 2
        let deleted = delete_browser_pdf_pages(&bytes, &[2]).unwrap();
        let del_doc = Document::load_mem(&deleted.data).unwrap();
        assert_eq!(page_label_texts(&del_doc), expected_p1, "{name} delete");

        // Reorder [2, 1]
        let reordered = reorder_browser_pdf_pages(&bytes, &[2, 1]).unwrap();
        let reo_doc = Document::load_mem(&reordered.data).unwrap();
        let mut expected_rev = expected_all.clone();
        expected_rev.reverse();
        assert_eq!(page_label_texts(&reo_doc), expected_rev, "{name} reorder");

        // Merge with control
        let merged = page_structure_bytes(PageStructureEdit::Merge, &[&bytes, &control_bytes]).unwrap();
        let merge_doc = Document::load_mem(&merged.data).unwrap();
        let mut expected_merged = expected_all.clone();
        expected_merged.extend(["1", "2"]);
        assert_eq!(page_label_texts(&merge_doc), expected_merged, "{name} merge");

        // Insert control after page 1
        let inserted = insert_browser_pdf_pages(&bytes, &control_bytes, 1).unwrap();
        let ins_doc = Document::load_mem(&inserted.data).unwrap();
        assert_eq!(ins_doc.get_pages().len(), 4, "{name} insert");

        // Split all & split first
        let split_out = crate::split_pages::split_pages_bytes(&bytes, &split_all).unwrap();
        let split_doc = Document::load_mem(&split_out.data).unwrap();
        assert_eq!(page_label_texts(&split_doc), expected_all, "{name} split all");
        if let Ok(pl) = split_doc.catalog().unwrap().get(b"PageLabels") {
            let pl_dict = split_doc.resolved(pl).unwrap().as_dict().unwrap();
            for pair in pl_dict.get(b"Nums").unwrap().as_array().unwrap().chunks_exact(2) {
                let key = pair[0].as_i64().unwrap();
                assert!((0..2).contains(&key), "{name} emitted out-of-range key {key}");
            }
        }

        let split_one = crate::split_pages::split_pages_bytes(&bytes, &split_first).unwrap();
        let split_one_doc = Document::load_mem(&split_one.data).unwrap();
        assert_eq!(page_label_texts(&split_one_doc), expected_p1, "{name} split first");
    }
}

#[test]
fn ws09c_l32_damaged_outlines_null_short_cycle_succeed_and_preserve_siblings() {
    let split_all = ws09_split_instructions(&[(0, 200.0, 100.0), (1, 300.0, 120.0)]);

    // 1. outline-null-dest and 2. outline-short-dest
    for (name, bad_dest) in [
        ("outline-null-dest", Object::Null),
        ("outline-short-dest", Object::Array(vec!["PLACEHOLDER".into()])),
    ] {
        let (mut doc, catalog_id, p1, _) = ws09_two_page_doc();
        let bad = if name == "outline-short-dest" {
            Object::Array(vec![Object::Reference(p1), "XYZ".into()])
        } else {
            bad_dest
        };
        let outlines_id = doc.new_object_id();
        let damaged = doc.add_object(dictionary! {
            "Title" => Object::string_literal("Damaged"),
            "Parent" => outlines_id,
            "Dest" => bad,
        });
        let valid = doc.add_object(dictionary! {
            "Title" => Object::string_literal("Valid"),
            "Parent" => outlines_id,
            "Prev" => damaged,
            "Dest" => vec![Object::Reference(p1), "Fit".into()],
        });
        doc.get_dictionary_mut(damaged).unwrap().set("Next", valid);
        doc.set_object(
            outlines_id,
            dictionary! {
                "Type" => "Outlines",
                "First" => damaged,
                "Last" => valid,
                "Count" => 2,
            },
        );
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("Outlines", outlines_id);
        let bytes = ws09_save(&mut doc);

        for (op, out_bytes) in [
            ("split", crate::split_pages::split_pages_bytes(&bytes, &split_all).unwrap().data),
            ("extract", extract_browser_pdf_pages(&bytes, &[1, 2]).unwrap().data),
        ] {
            let out = Document::load_mem(&out_bytes).unwrap();
            ws09_assert_no_null_dest_arrays(&out);
            let out_p1 = out.get_pages()[&1];
            let root_id = out.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap();
            let root = out.get_dictionary(root_id).unwrap();
            assert_eq!(root.get(b"Count").unwrap().as_i64().unwrap(), 2, "{name} {op}");
            let first_id = root.get(b"First").unwrap().as_reference().unwrap();
            let first = out.get_dictionary(first_id).unwrap();
            assert_eq!(first.get(b"Title").unwrap().as_str().unwrap(), b"Damaged", "{name} {op}");
            // Split needs coordinates to pick an output half; a copy only needs the page.
            if name == "outline-short-dest" && op == "extract" {
                assert_eq!(
                    first.get(b"Dest").unwrap().as_array().unwrap(),
                    &vec![Object::Reference(out_p1), "XYZ".into()]
                );
            } else {
                assert!(first.get(b"Dest").is_err(), "{name} {op} broken dest must be dropped");
            }
            let second_id = first.get(b"Next").unwrap().as_reference().unwrap();
            let second = out.get_dictionary(second_id).unwrap();
            assert_eq!(second.get(b"Title").unwrap().as_str().unwrap(), b"Valid", "{name} {op}");
            assert_eq!(
                second.get(b"Dest").unwrap().as_array().unwrap()[0],
                Object::Reference(out_p1),
                "{name} {op} valid sibling must target output page 1"
            );
        }
    }

    // 3. outline-cycle (self-cycle on Next plus closed child count check)
    let (mut doc, catalog_id, p1, _) = ws09_two_page_doc();
    let outlines_id = doc.new_object_id();
    let item1 = doc.new_object_id();
    doc.set_object(
        item1,
        dictionary! {
            "Title" => Object::string_literal("Valid item"),
            "Parent" => outlines_id,
            "Next" => item1, // cycle!
            "Dest" => vec![Object::Reference(p1), "Fit".into()],
        },
    );
    doc.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => item1,
            "Last" => item1,
            "Count" => 1,
        },
    );
    doc.get_dictionary_mut(catalog_id)
        .unwrap()
        .set("Outlines", outlines_id);
    let bytes = ws09_save(&mut doc);

    for (op, out_bytes) in [
        ("split", crate::split_pages::split_pages_bytes(&bytes, &split_all).unwrap().data),
        ("extract", extract_browser_pdf_pages(&bytes, &[1]).unwrap().data),
    ] {
        let out = Document::load_mem(&out_bytes).unwrap();
        let root_id = out.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap();
        let root = out.get_dictionary(root_id).unwrap();
        let first_id = root.get(b"First").unwrap().as_reference().unwrap();
        let last_id = root.get(b"Last").unwrap().as_reference().unwrap();
        assert_eq!(first_id, last_id, "cycle {op}");
        assert_eq!(root.get(b"Count").unwrap().as_i64().unwrap(), 1, "cycle {op}");
        let item = out.get_dictionary(first_id).unwrap();
        assert!(item.get(b"Next").is_err(), "cycle edge must be cut in {op}");
        assert_eq!(
            item.get(b"Dest").unwrap().as_array().unwrap()[0],
            Object::Reference(out.get_pages()[&1]),
            "cycle {op}"
        );
    }
}

#[test]
fn ws09c_l33_local_integer_ordinals_remap_while_gotor_ordinals_stay_byte_identical() {
    let (mut doc, catalog_id, p1, _) = ws09_two_page_doc();
    let outlines_id = doc.new_object_id();
    let local_ord = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Local ordinal"),
        "Parent" => outlines_id,
        "Dest" => vec![Object::Integer(0), "Fit".into()],
    });
    let oob_ord = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Out of bounds ordinal"),
        "Parent" => outlines_id,
        "Prev" => local_ord,
        "Dest" => vec![Object::Integer(99), "Fit".into()],
    });
    let remote = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Remote GoToR"),
        "Parent" => outlines_id,
        "Prev" => oob_ord,
        "A" => dictionary! {
            "S" => "GoToR",
            "F" => Object::string_literal("other.pdf"),
            "D" => vec![Object::Integer(0), "Fit".into()],
            "NewWindow" => true,
        },
    });
    doc.get_dictionary_mut(local_ord).unwrap().set("Next", oob_ord);
    doc.get_dictionary_mut(oob_ord).unwrap().set("Next", remote);
    doc.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => local_ord,
            "Last" => remote,
            "Count" => 3,
        },
    );
    let link = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => vec![5.into(), 5.into(), 30.into(), 25.into()],
        "Dest" => vec![Object::Integer(0), "Fit".into()],
    });
    doc.get_dictionary_mut(p1)
        .unwrap()
        .set("Annots", vec![Object::Reference(link)]);
    let cat = doc.get_dictionary_mut(catalog_id).unwrap();
    cat.set("Outlines", outlines_id);
    cat.set("OpenAction", vec![Object::Integer(0), "Fit".into()]);
    let bytes = ws09_save(&mut doc);

    let split_all = ws09_split_instructions(&[(0, 200.0, 100.0), (1, 300.0, 120.0)]);
    let (mut other, _, _, _) = ws09_two_page_doc();
    let other_bytes = ws09_save(&mut other);

    for (op, out_bytes, expected_target_page) in [
        ("split", crate::split_pages::split_pages_bytes(&bytes, &split_all).unwrap().data, 1u32),
        ("extract", extract_browser_pdf_pages(&bytes, &[1, 2]).unwrap().data, 1u32),
        ("merge-second", page_structure_bytes(PageStructureEdit::Merge, &[&other_bytes, &bytes]).unwrap().data, 3u32),
    ] {
        let out = Document::load_mem(&out_bytes).unwrap();
        let expected_page_id = out.get_pages()[&expected_target_page];

        if op != "merge-second" {
            let open_action = out.catalog().unwrap().get(b"OpenAction").unwrap().as_array().unwrap();
            assert_eq!(open_action[0], Object::Reference(expected_page_id), "{op} OpenAction");
        }

        // Link annotation on the target page must resolve ordinal 0 -> expected_page_id.
        let link_obj = get_page_annots(&out, expected_page_id).unwrap().remove(0);
        let link_dict = out.resolved(&link_obj).unwrap().as_dict().unwrap();
        assert_eq!(
            link_dict.get(b"Dest").unwrap().as_array().unwrap()[0],
            Object::Reference(expected_page_id),
            "{op} Link"
        );

        let root_id = out.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap();
        let n1_id = out.get_dictionary(root_id).unwrap().get(b"First").unwrap().as_reference().unwrap();
        let n1 = out.get_dictionary(n1_id).unwrap();
        assert_eq!(
            n1.get(b"Dest").unwrap().as_array().unwrap()[0],
            Object::Reference(expected_page_id),
            "{op} outline local ordinal"
        );

        let n2_id = n1.get(b"Next").unwrap().as_reference().unwrap();
        let n2 = out.get_dictionary(n2_id).unwrap();
        assert!(n2.get(b"Dest").is_err(), "{op} out-of-bounds local ordinal must drop");

        let n3_id = n2.get(b"Next").unwrap().as_reference().unwrap();
        let n3 = out.get_dictionary(n3_id).unwrap();
        let gotor = n3.get(b"A").unwrap().as_dict().unwrap();
        assert_eq!(gotor.get(b"S").unwrap().as_name().unwrap(), b"GoToR", "{op}");
        assert_eq!(
            gotor.get(b"D").unwrap().as_array().unwrap(),
            &vec![Object::Integer(0), "Fit".into()],
            "{op} GoToR remote ordinal must stay byte-identical"
        );
    }
}

#[test]
fn ws09c_l34_l71_preserves_uri_named_actions_splices_next_and_drops_excluded_open_action_and_dests() {
    let (mut doc, catalog_id, p1, p2) = ws09_two_page_doc();
    let shared_named = doc.add_object(dictionary! {
        "S" => "Named",
        "N" => "FirstPage",
    });
    let outlines_id = doc.new_object_id();
    let uri_item = doc.add_object(dictionary! {
        "Title" => Object::string_literal("URI with Next"),
        "Parent" => outlines_id,
        "A" => dictionary! {
            "S" => "URI",
            "URI" => Object::string_literal("https://example.invalid/"),
            "Next" => vec![
                dictionary! {
                    "S" => "GoTo",
                    "D" => vec![Object::Reference(p2), "Fit".into()],
                    "Next" => Object::Reference(shared_named),
                }.into(),
                Object::Reference(shared_named),
            ],
        },
    });
    let named_item = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Named plus go-to"),
        "Parent" => outlines_id,
        "Prev" => uri_item,
        "A" => dictionary! {
            "S" => "Named",
            "N" => "FirstPage",
            "Next" => dictionary! {
                "S" => "GoTo",
                "D" => vec![Object::Reference(p1), "Fit".into()],
            },
        },
    });
    doc.get_dictionary_mut(uri_item).unwrap().set("Next", named_item);
    doc.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => uri_item,
            "Last" => named_item,
            "Count" => 2,
        },
    );
    let cat = doc.get_dictionary_mut(catalog_id).unwrap();
    cat.set("Outlines", outlines_id);
    cat.set(
        "Dests",
        dictionary! {
            "Keep" => vec![Object::Reference(p1), "FitBH".into(), 50.into()],
            "Drop" => vec![Object::Reference(p2), "Fit".into()],
        },
    );
    cat.set(
        "Names",
        dictionary! {
            "Dests" => dictionary! {
                "Names" => vec![
                    Object::string_literal("KeepName"),
                    dictionary! { "D" => vec![Object::Reference(p1), "XYZ".into(), Object::Null, 55.into(), Object::Null] }.into(),
                    Object::string_literal("DropName"),
                    vec![Object::Reference(p2), "Fit".into()].into(),
                ],
            },
        },
    );
    // OpenAction targeting p1 with a dormant external URI /Next.
    cat.set(
        "OpenAction",
        dictionary! {
            "S" => "GoTo",
            "D" => vec![Object::Reference(p1), "FitR".into(), 10.into(), 10.into(), 100.into(), 70.into()],
            "Next" => dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("https://dormant.invalid/"),
            },
        },
    );
    let bytes = ws09_save(&mut doc);

    // 1. Extract page 2 (excludes p1): OpenAction must be REMOVED (no [null /FitR ...], dormant URI NOT promoted!).
    let ext_p2 = extract_browser_pdf_pages(&bytes, &[2]).unwrap();
    let ext_p2_doc = Document::load_mem(&ext_p2.data).unwrap();
    ws09_assert_no_null_dest_arrays(&ext_p2_doc);
    assert!(
        ext_p2_doc.catalog().unwrap().get(b"OpenAction").is_err(),
        "failed OpenAction root must be removed without promoting dormant /Next"
    );

    // 2. Split page 2 only: same guarantee!
    let split_p2 = crate::split_pages::split_pages_bytes(
        &bytes,
        &ws09_split_instructions(&[(1, 300.0, 120.0)]),
    )
    .unwrap();
    let split_p2_doc = Document::load_mem(&split_p2.data).unwrap();
    ws09_assert_no_null_dest_arrays(&split_p2_doc);
    assert!(
        split_p2_doc.catalog().unwrap().get(b"OpenAction").is_err(),
        "split must also remove failed OpenAction root without promoting dormant /Next"
    );

    // 3. Extract page 1 (keeps p1, excludes p2):
    //    - Dests keeps Keep and drops Drop; Names/Dests keeps KeepName and drops DropName.
    //    - URI root survives; broken GoTo(p2) in /Next is omitted while its valid successor
    //      shared_named is spliced AND the second shared_named sibling also survives!
    let ext_p1 = extract_browser_pdf_pages(&bytes, &[1]).unwrap();
    let ext_p1_doc = Document::load_mem(&ext_p1.data).unwrap();
    ws09_assert_no_null_dest_arrays(&ext_p1_doc);
    let dests = ext_p1_doc.catalog().unwrap().get(b"Dests").unwrap().as_dict().unwrap();
    assert!(dests.has(b"Keep") && !dests.has(b"Drop"));
    let names_dests = ext_p1_doc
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
    assert_eq!(names_dests.len(), 2);
    assert_eq!(names_dests[0].as_str().unwrap(), b"KeepName");

    let root_id = ext_p1_doc.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap();
    let u_id = ext_p1_doc.get_dictionary(root_id).unwrap().get(b"First").unwrap().as_reference().unwrap();
    let u_action = ext_p1_doc.get_dictionary(u_id).unwrap().get(b"A").unwrap().as_dict().unwrap();
    assert_eq!(u_action.get(b"S").unwrap().as_name().unwrap(), b"URI");
    let next_arr = u_action.get(b"Next").unwrap().as_array().unwrap();
    assert_eq!(next_arr.len(), 2, "spliced successor + shared acyclic sibling must both survive");
    assert_eq!(next_arr[0].as_dict().unwrap().get(b"S").unwrap().as_name().unwrap(), b"Named");
    assert_eq!(next_arr[1].as_dict().unwrap().get(b"S").unwrap().as_name().unwrap(), b"Named");

    // 4. Merge with control PDF: URI and Named roots AND their remapped GoTo /Next targets survive!
    let (mut control, _, _, _) = ws09_two_page_doc();
    let control_bytes = ws09_save(&mut control);
    let merged = page_structure_bytes(PageStructureEdit::Merge, &[&control_bytes, &bytes]).unwrap();
    let merge_doc = Document::load_mem(&merged.data).unwrap();
    ws09_assert_no_null_dest_arrays(&merge_doc);
    let m_root_id = merge_doc.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap();
    let m_u_id = merge_doc.get_dictionary(m_root_id).unwrap().get(b"First").unwrap().as_reference().unwrap();
    let m_u_action = merge_doc.get_dictionary(m_u_id).unwrap().get(b"A").unwrap().as_dict().unwrap();
    assert_eq!(m_u_action.get(b"S").unwrap().as_name().unwrap(), b"URI");
    let m_next = m_u_action.get(b"Next").unwrap().as_array().unwrap();
    let m_goto_p4 = m_next[0].as_dict().unwrap();
    assert_eq!(m_goto_p4.get(b"S").unwrap().as_name().unwrap(), b"GoTo");
    assert_eq!(
        m_goto_p4.get(b"D").unwrap().as_array().unwrap()[0],
        Object::Reference(merge_doc.get_pages()[&4])
    );
    let m_n_id = merge_doc.get_dictionary(m_u_id).unwrap().get(b"Next").unwrap().as_reference().unwrap();
    let m_n_action = merge_doc.get_dictionary(m_n_id).unwrap().get(b"A").unwrap().as_dict().unwrap();
    assert_eq!(m_n_action.get(b"S").unwrap().as_name().unwrap(), b"Named");
    let m_n_next = m_n_action.get(b"Next").unwrap().as_dict().unwrap();
    assert_eq!(
        m_n_next.get(b"D").unwrap().as_array().unwrap()[0],
        Object::Reference(merge_doc.get_pages()[&3])
    );
}

#[test]
fn ws09c_l69_merges_dr_renames_colliding_fonts_rewrites_da_and_sets_need_appearances_conditionally() {
    // Unit-check /DA parser directly on escaped names, string literals, comments, and non-Tf ops.
    let renames = HashMap::from([
        (b"Custom".to_vec(), b"Custom_1".to_vec()),
        (b"My Font".to_vec(), b"My Font_1".to_vec()),
    ]);
    let da = b"% /Custom 12 Tf\n(/Custom 12 Tf) Tj /My#20Font 10.5 Tf 0 0 1 rg /Custom 12 Tf";
    let rewritten = crate::page_structure_edit::rewrite_da_font_names(da, |name| {
        renames.get(name).map(Vec::as_slice)
    }).unwrap();
    assert_eq!(
        String::from_utf8(rewritten).unwrap(),
        "% /Custom 12 Tf\n(/Custom 12 Tf) Tj /My#20Font_1 10.5 Tf 0 0 1 rg /Custom_1 12 Tf"
    );

    // Build Primary PDF with /DR /Font { /Custom -> Helvetica }, /DA (/Custom 10 Tf 0 g), NO NeedAppearances.
    let (mut primary, p_cat, p_p1, _) = ws09_two_page_doc();
    let p_font = primary.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let p_ap_stream = primary.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 95.into(), 30.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "Custom" => p_font } },
        },
        b"BT /Custom 10 Tf 2 8 Td (Primary) Tj ET".to_vec(),
    ));
    let p_widget = primary.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("PrimaryField"),
        "V" => Object::string_literal("Primary"),
        "P" => p_p1,
        "Rect" => vec![5.into(), 5.into(), 100.into(), 35.into()],
        "AP" => dictionary! { "N" => p_ap_stream },
    });
    primary
        .get_dictionary_mut(p_p1)
        .unwrap()
        .set("Annots", vec![Object::Reference(p_widget)]);
    primary.get_dictionary_mut(p_cat).unwrap().set(
        "AcroForm",
        dictionary! {
            "Fields" => vec![Object::Reference(p_widget)],
            "DA" => Object::string_literal("/Custom 10 Tf 0 g"),
            "DR" => dictionary! { "Font" => dictionary! { "Custom" => p_font } },
        },
    );
    let primary_bytes = ws09_save(&mut primary);

    // Case 1: Imported PDF with colliding /Custom (Courier) + reserved /Custom_1 (Times-Roman),
    // one field inheriting doc /DA, one child with explicit /DA, and NO /AP -> sets NeedAppearances true.
    let (mut imp_no_ap, i_cat, i_p1, i_p2) = ws09_two_page_doc();
    let i_courier = imp_no_ap.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Courier",
    });
    let i_times = imp_no_ap.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Times-Roman",
    });
    let i_f1 = imp_no_ap.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("ImportedNoAP"),
        "V" => Object::string_literal("Merged Value"),
        "P" => i_p1,
        "Rect" => vec![5.into(), 5.into(), 120.into(), 35.into()],
    });
    let i_parent = imp_no_ap.new_object_id();
    let i_child = imp_no_ap.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Parent" => i_parent,
        "P" => i_p2,
        "Rect" => vec![15.into(), 45.into(), 120.into(), 75.into()],
        "DA" => Object::string_literal("/Custom 9 Tf 1 0 0 rg"),
    });
    imp_no_ap.set_object(
        i_parent,
        dictionary! {
            "FT" => "Tx",
            "T" => Object::string_literal("InheritedField"),
            "V" => Object::string_literal("Inherited Value"),
            "Kids" => vec![Object::Reference(i_child)],
        },
    );
    imp_no_ap
        .get_dictionary_mut(i_p1)
        .unwrap()
        .set("Annots", vec![Object::Reference(i_f1)]);
    imp_no_ap
        .get_dictionary_mut(i_p2)
        .unwrap()
        .set("Annots", vec![Object::Reference(i_child)]);
    imp_no_ap.get_dictionary_mut(i_cat).unwrap().set(
        "AcroForm",
        dictionary! {
            "Fields" => vec![Object::Reference(i_f1), Object::Reference(i_parent)],
            "DA" => Object::string_literal("/Custom 12 Tf 0 g"),
            "DR" => dictionary! {
                "Font" => dictionary! {
                    "Custom" => i_courier,
                    "Custom_1" => i_times,
                },
            },
            "NeedAppearances" => true,
        },
    );
    let imp_no_ap_bytes = ws09_save(&mut imp_no_ap);

    let merged =
        page_structure_bytes(PageStructureEdit::Merge, &[&primary_bytes, &imp_no_ap_bytes]).unwrap();
    let out = Document::load_mem(&merged.data).unwrap();
    let acro = out.catalog().unwrap().get(b"AcroForm").unwrap().as_dict().unwrap();
    // Primary /DA is preserved.
    assert_eq!(acro.get(b"DA").unwrap().as_str().unwrap(), b"/Custom 10 Tf 0 g");
    // /NeedAppearances is set true because imported widgets lack /AP.
    assert!(acro.get(b"NeedAppearances").unwrap().as_bool().unwrap());
    // /DR /Font keeps primary /Custom (Helvetica), keeps incoming /Custom_1 (Times-Roman),
    // and allocates /Custom_2 (Courier) for the colliding imported /Custom!
    let fonts = acro
        .get(b"DR")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"Font")
        .unwrap()
        .as_dict()
        .unwrap();
    let base_font = |name: &[u8]| {
        let id = fonts.get(name).unwrap().as_reference().unwrap();
        out.get_dictionary(id)
            .unwrap()
            .get(b"BaseFont")
            .unwrap()
            .as_name()
            .unwrap()
            .to_vec()
    };
    assert_eq!(base_font(b"Custom"), b"Helvetica");
    assert_eq!(base_font(b"Custom_1"), b"Times-Roman");
    assert_eq!(base_font(b"Custom_2"), b"Courier");

    // Imported root without explicit /DA inherited remapped doc /DA (/Custom_2 12 Tf 0 g);
    // descendant widget kept its own remapped explicit override (/Custom_2 9 Tf 1 0 0 rg).
    let fields = acro.get(b"Fields").unwrap().as_array().unwrap();
    let imp_root = out.get_dictionary(fields[1].as_reference().unwrap()).unwrap();
    assert_eq!(imp_root.get(b"DA").unwrap().as_str().unwrap(), b"/Custom_2 12 Tf 0 g");
    let inh_parent = out.get_dictionary(fields[2].as_reference().unwrap()).unwrap();
    assert_eq!(inh_parent.get(b"DA").unwrap().as_str().unwrap(), b"/Custom_2 12 Tf 0 g");
    let inh_child_id = inh_parent.get(b"Kids").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    let inh_child = out.get_dictionary(inh_child_id).unwrap();
    assert_eq!(
        inh_child.get(b"DA").unwrap().as_str().unwrap(),
        b"/Custom_2 9 Tf 1 0 0 rg"
    );

    // Case 2: Imported PDF whose ONLY terminal widget has a valid stored /AP (even though
    // imported catalog sets /NeedAppearances true) must NOT set /NeedAppearances on output!
    let (mut imp_with_ap, w_cat, w_p1, _) = ws09_two_page_doc();
    let w_font = imp_with_ap.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Courier",
    });
    let w_ap = imp_with_ap.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 95.into(), 30.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "Custom" => w_font } },
        },
        b"BT /Custom 12 Tf 2 8 Td (StoredAP) Tj ET".to_vec(),
    ));
    let w_parent = imp_with_ap.new_object_id();
    let w_widget = imp_with_ap.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Parent" => w_parent,
        "P" => w_p1,
        "Rect" => vec![5.into(), 5.into(), 100.into(), 35.into()],
        "AP" => dictionary! { "N" => w_ap },
    });
    imp_with_ap.set_object(
        w_parent,
        dictionary! {
            "FT" => "Tx",
            "T" => Object::string_literal("StoredField"),
            "V" => Object::string_literal("StoredAP"),
            "Kids" => vec![Object::Reference(w_widget)],
        },
    );
    imp_with_ap
        .get_dictionary_mut(w_p1)
        .unwrap()
        .set("Annots", vec![Object::Reference(w_widget)]);
    imp_with_ap.get_dictionary_mut(w_cat).unwrap().set(
        "AcroForm",
        dictionary! {
            "Fields" => vec![Object::Reference(w_parent)],
            "DA" => Object::string_literal("/Custom 12 Tf 0 g"),
            "DR" => dictionary! { "Font" => dictionary! { "Custom" => w_font } },
            "NeedAppearances" => true,
        },
    );
    let imp_with_ap_bytes = ws09_save(&mut imp_with_ap);

    let (mut plain, _, _, _) = ws09_two_page_doc();
    let plain_bytes = ws09_save(&mut plain);

    let merged_ap =
        page_structure_bytes(PageStructureEdit::Merge, &[&plain_bytes, &imp_with_ap_bytes]).unwrap();
    let out_ap = Document::load_mem(&merged_ap.data).unwrap();
    let acro_ap = out_ap.catalog().unwrap().get(b"AcroForm").unwrap().as_dict().unwrap();
    // Primary had no /DA -> adopts imported doc /DA.
    assert_eq!(acro_ap.get(b"DA").unwrap().as_str().unwrap(), b"/Custom 12 Tf 0 g");
    // Terminal widget has valid stored /AP (even though parent has no /AP and source had
    // NeedAppearances true) -> output must NOT set NeedAppearances!
    assert!(
        acro_ap.get(b"NeedAppearances").is_err(),
        "stored-AP-only import must not blanket-OR NeedAppearances"
    );
}

fn assert_hex_trailer_id_pair(document: &Document) -> (Vec<u8>, Vec<u8>) {
    let items = document
        .trailer
        .get(b"ID")
        .expect("output trailer must contain /ID")
        .as_array()
        .expect("output trailer /ID must be a direct array");
    assert_eq!(items.len(), 2, "output trailer /ID must have two elements");
    let first = match &items[0] {
        Object::String(bytes, StringFormat::Hexadecimal) => bytes.clone(),
        other => panic!("expected direct hexadecimal ID[0], got {other:?}"),
    };
    let second = match &items[1] {
        Object::String(bytes, StringFormat::Hexadecimal) => bytes.clone(),
        other => panic!("expected direct hexadecimal ID[1], got {other:?}"),
    };
    assert!(!first.is_empty(), "ID[0] must be non-empty");
    assert_eq!(second.len(), 16, "minted ID[1] must be 16 bytes");
    (first, second)
}

fn build_labeled_pages_pdf(labels: &[&str], trailer_id: Option<Object>) -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let mut kids = Vec::new();
    for label in labels {
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            format!("BT /F1 12 Tf 20 50 Td ({label}) Tj ET").into_bytes(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content_id,
        });
        kids.push(Object::Reference(page_id));
    }
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => labels.len() as i64,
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
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn page_content_strings(document: &Document) -> Vec<String> {
    document
        .get_pages()
        .into_values()
        .map(|page_id| String::from_utf8_lossy(&document.get_page_content(page_id)).into_owned())
        .collect()
}

#[test]
fn page_structure_edits_preserve_and_mint_trailer_ids_across_operations() {
    let primary_id0 = vec![0x00, 0x01, 0x7f, 0x80, 0xfe, 0xff, b'(', b')', b'\\', 0x42];
    let primary_id1 = vec![0xaa; 16];
    let secondary_id0 = vec![0x11; 16];
    let secondary_id1 = vec![0x22; 16];

    let primary_bytes = build_labeled_pages_pdf(
        &["Primary-1", "Primary-2", "Primary-3"],
        Some(Object::Array(vec![
            Object::String(primary_id0.clone(), StringFormat::Literal),
            Object::String(primary_id1.clone(), StringFormat::Hexadecimal),
        ])),
    );
    let primary_snapshot = primary_bytes.clone();
    let secondary_bytes = build_labeled_pages_pdf(
        &["Secondary-1"],
        Some(Object::Array(vec![
            Object::String(secondary_id0.clone(), StringFormat::Hexadecimal),
            Object::String(secondary_id1.clone(), StringFormat::Hexadecimal),
        ])),
    );

    // Reorder: same document -> preserves exact nonstandard raw bytes of ID[0], mints 16-byte ID[1].
    let reordered =
        page_structure_bytes(PageStructureEdit::Reorder(&[3, 1, 2]), &[&primary_bytes]).unwrap();
    let reordered_doc = Document::load_mem(&reordered.data).unwrap();
    let (reordered_id0, reordered_id1) = assert_hex_trailer_id_pair(&reordered_doc);
    assert_eq!(reordered_id0, primary_id0);
    assert_ne!(reordered_id1, primary_id1);
    assert_ne!(reordered_id1, primary_id0);
    let contents = page_content_strings(&reordered_doc);
    assert!(contents[0].contains("Primary-3"));
    assert!(contents[1].contains("Primary-1"));
    assert!(contents[2].contains("Primary-2"));

    // Re-editing the reordered result keeps the original permanent ID and mints a new changing ID.
    let re_edited =
        page_structure_bytes(PageStructureEdit::Delete(&[2]), &[&reordered.data]).unwrap();
    let re_edited_doc = Document::load_mem(&re_edited.data).unwrap();
    let (re_edited_id0, re_edited_id1) = assert_hex_trailer_id_pair(&re_edited_doc);
    assert_eq!(re_edited_id0, primary_id0);
    assert_ne!(re_edited_id1, reordered_id1);

    // Delete: same document -> preserves primary ID[0] and mints a fresh ID[1].
    let deleted =
        page_structure_bytes(PageStructureEdit::Delete(&[2]), &[&primary_bytes]).unwrap();
    let deleted_doc = Document::load_mem(&deleted.data).unwrap();
    let (deleted_id0, deleted_id1) = assert_hex_trailer_id_pair(&deleted_doc);
    assert_eq!(deleted_id0, primary_id0);
    assert_ne!(deleted_id1, primary_id1);
    assert_ne!(deleted_id1, reordered_id1);

    // Insert: same document -> inherits primary ID[0], never secondary's.
    let inserted = page_structure_bytes(
        PageStructureEdit::Insert { after_page: 1 },
        &[&primary_bytes, &secondary_bytes],
    )
    .unwrap();
    let inserted_doc = Document::load_mem(&inserted.data).unwrap();
    let (inserted_id0, inserted_id1) = assert_hex_trailer_id_pair(&inserted_doc);
    assert_eq!(inserted_id0, primary_id0);
    assert_ne!(inserted_id1, primary_id1);
    assert_ne!(inserted_id1, secondary_id0);
    assert_ne!(inserted_id1, secondary_id1);
    assert_eq!(inserted_doc.get_pages().len(), 4);

    // Extract (subset and all-pages): derivative -> fresh equal pair; independent exports differ.
    let extract_a =
        page_structure_bytes(PageStructureEdit::extract(&[1, 2]), &[&primary_bytes]).unwrap();
    let extract_b =
        page_structure_bytes(PageStructureEdit::extract(&[1, 2]), &[&primary_bytes]).unwrap();
    let extract_all =
        page_structure_bytes(PageStructureEdit::extract(&[1, 2, 3]), &[&primary_bytes]).unwrap();
    let (ext_a0, ext_a1) = assert_hex_trailer_id_pair(&Document::load_mem(&extract_a.data).unwrap());
    let (ext_b0, ext_b1) = assert_hex_trailer_id_pair(&Document::load_mem(&extract_b.data).unwrap());
    let (ext_all0, ext_all1) =
        assert_hex_trailer_id_pair(&Document::load_mem(&extract_all.data).unwrap());
    assert_eq!(ext_a0, ext_a1);
    assert_eq!(ext_a0.len(), 16);
    assert_ne!(ext_a0, primary_id0);
    assert_eq!(ext_b0, ext_b1);
    assert_ne!(ext_a0, ext_b0, "independent extracts must get distinct permanent IDs");
    assert_eq!(ext_all0, ext_all1);
    assert_ne!(ext_all0, primary_id0);

    // Merge (two-input and one-input): derivative -> fresh equal pair; independent merges differ.
    let merge_a =
        page_structure_bytes(PageStructureEdit::Merge, &[&primary_bytes, &secondary_bytes]).unwrap();
    let merge_b =
        page_structure_bytes(PageStructureEdit::Merge, &[&primary_bytes, &secondary_bytes]).unwrap();
    let merge_single =
        page_structure_bytes(PageStructureEdit::Merge, &[&primary_bytes]).unwrap();
    let (m_a0, m_a1) = assert_hex_trailer_id_pair(&Document::load_mem(&merge_a.data).unwrap());
    let (m_b0, m_b1) = assert_hex_trailer_id_pair(&Document::load_mem(&merge_b.data).unwrap());
    let (m_s0, m_s1) = assert_hex_trailer_id_pair(&Document::load_mem(&merge_single.data).unwrap());
    assert_eq!(m_a0, m_a1);
    assert_eq!(m_a0.len(), 16);
    assert_ne!(m_a0, primary_id0);
    assert_ne!(m_a0, secondary_id0);
    assert_eq!(m_b0, m_b1);
    assert_ne!(m_a0, m_b0, "independent merges must get distinct permanent IDs");
    assert_eq!(m_s0, m_s1);
    assert_ne!(m_s0, primary_id0);

    assert_eq!(primary_bytes, primary_snapshot, "source bytes stay untouched");
}

#[test]
fn page_structure_trailer_id_edge_cases_recover_or_initialize_cleanly() {
    // One-element array preserves its sole byte string.
    let one_elem = build_labeled_pages_pdf(
        &["A", "B"],
        Some(Object::Array(vec![Object::String(
            vec![1, 2, 3, 4, 5],
            StringFormat::Hexadecimal,
        )])),
    );
    let out = page_structure_bytes(PageStructureEdit::Reorder(&[2, 1]), &[&one_elem]).unwrap();
    let (id0, id1) = assert_hex_trailer_id_pair(&Document::load_mem(&out.data).unwrap());
    assert_eq!(id0, vec![1, 2, 3, 4, 5]);
    assert_ne!(id0, id1);

    // Invalid second element still preserves a valid first element.
    let bad_mate = build_labeled_pages_pdf(
        &["A", "B"],
        Some(Object::Array(vec![
            Object::String(vec![0xde, 0xad, 0xbe], StringFormat::Hexadecimal),
            Object::Integer(99),
        ])),
    );
    let out = page_structure_bytes(PageStructureEdit::Reorder(&[2, 1]), &[&bad_mate]).unwrap();
    let (id0, _) = assert_hex_trailer_id_pair(&Document::load_mem(&out.data).unwrap());
    assert_eq!(id0, vec![0xde, 0xad, 0xbe]);

    // Bare legacy byte string recovers as ID[0].
    let bare = build_labeled_pages_pdf(
        &["A", "B"],
        Some(Object::String(
            b"\0legacy\xff".to_vec(),
            StringFormat::Literal,
        )),
    );
    let out = page_structure_bytes(PageStructureEdit::Reorder(&[2, 1]), &[&bare]).unwrap();
    let (id0, _) = assert_hex_trailer_id_pair(&Document::load_mem(&out.data).unwrap());
    assert_eq!(id0, b"\0legacy\xff");

    // Plaintext indirect /ID array and indirect first element both dereference cleanly.
    for indirect_element in [false, true] {
        let mut doc = Document::load_mem(&build_labeled_pages_pdf(&["A", "B"], None)).unwrap();
        let expected = vec![0xde, 0xad, 0xbe, 0xef, 0x00, 0xff];
        let id_entry = if indirect_element {
            let elem_id = doc.add_object(Object::String(
                expected.clone(),
                StringFormat::Hexadecimal,
            ));
            Object::Array(vec![
                Object::Reference(elem_id),
                Object::String(vec![0xca, 0xfe], StringFormat::Hexadecimal),
            ])
        } else {
            let arr_id = doc.add_object(Object::Array(vec![
                Object::String(expected.clone(), StringFormat::Hexadecimal),
                Object::String(vec![0xca, 0xfe], StringFormat::Hexadecimal),
            ]));
            Object::Reference(arr_id)
        };
        doc.trailer.set("ID", id_entry);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let out = page_structure_bytes(PageStructureEdit::Reorder(&[2, 1]), &[&bytes]).unwrap();
        let (id0, id1) = assert_hex_trailer_id_pair(&Document::load_mem(&out.data).unwrap());
        assert_eq!(id0, expected);
        assert_ne!(id1, vec![0xca, 0xfe]);
    }

    // Missing, null, empty, non-string first element, and dangling indirect /ID initialize fresh equal pairs.
    for malformed in [
        None,
        Some(Object::Null),
        Some(Object::Array(vec![])),
        Some(Object::Array(vec![
            Object::String(vec![], StringFormat::Hexadecimal),
            Object::String(vec![0xab; 16], StringFormat::Hexadecimal),
        ])),
        Some(Object::Array(vec![
            Object::Integer(42),
            Object::String(vec![0xab; 16], StringFormat::Hexadecimal),
        ])),
        Some(Object::Reference((999, 0))),
    ] {
        let pdf = build_labeled_pages_pdf(&["A", "B"], malformed);
        let out = page_structure_bytes(PageStructureEdit::Reorder(&[2, 1]), &[&pdf]).unwrap();
        let (id0, id1) = assert_hex_trailer_id_pair(&Document::load_mem(&out.data).unwrap());
        assert_eq!(id0.len(), 16);
        assert_eq!(id0, id1);
    }
}

#[test]
fn page_structure_edit_on_empty_password_encrypted_r3_and_r4_mints_plaintext_id() {
    use lopdf::encryption::crypt_filters::{Aes128CryptFilter, CryptFilter};

    let expected_id0: Vec<u8> = (1u8..=16).collect();
    let original_id1: Vec<u8> = (1u8..=16).rev().collect();
    let make_doc = || {
        Document::load_mem(&build_labeled_pages_pdf(
            &["EncPage-1", "EncPage-2"],
            Some(Object::Array(vec![
                Object::String(expected_id0.clone(), StringFormat::Literal),
                Object::String(original_id1.clone(), StringFormat::Literal),
            ])),
        ))
        .unwrap()
    };

    let encrypt_doc = |mut doc: Document, version: lopdf::EncryptionVersion| {
        let state = lopdf::EncryptionState::try_from(version).unwrap();
        doc.encrypt(&state).unwrap();
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    };

    let r3_source = make_doc();
    let r3_empty = encrypt_doc(
        r3_source.clone(),
        lopdf::EncryptionVersion::V2 {
            document: &r3_source,
            owner_password: "owner-secret",
            user_password: "",
            key_length: 128,
            permissions: lopdf::Permissions::all(),
        },
    );
    let r3_locked = encrypt_doc(
        r3_source.clone(),
        lopdf::EncryptionVersion::V2 {
            document: &r3_source,
            owner_password: "owner-secret",
            user_password: "user-secret",
            key_length: 128,
            permissions: lopdf::Permissions::all(),
        },
    );

    let mut crypt_filters = BTreeMap::new();
    crypt_filters.insert(
        b"StdCF".to_vec(),
        std::sync::Arc::new(Aes128CryptFilter) as std::sync::Arc<dyn CryptFilter>,
    );
    let r4_source = make_doc();
    let r4_empty = encrypt_doc(
        r4_source.clone(),
        lopdf::EncryptionVersion::V4 {
            document: &r4_source,
            encrypt_metadata: true,
            crypt_filters,
            stream_filter: b"StdCF".to_vec(),
            string_filter: b"StdCF".to_vec(),
            owner_password: "owner-secret",
            user_password: "",
            permissions: lopdf::Permissions::all(),
        },
    );

    for (label, bytes) in [("R3", r3_empty), ("R4", r4_empty)] {
        let reordered =
            page_structure_bytes(PageStructureEdit::Reorder(&[2, 1]), &[&bytes]).unwrap();
        let out = Document::load_mem(&reordered.data).unwrap();
        assert!(!out.is_encrypted(), "{label} output must be plaintext");
        let (id0, id1) = assert_hex_trailer_id_pair(&out);
        assert_eq!(id0, expected_id0, "{label} must preserve ID[0]");
        assert_ne!(id1, original_id1, "{label} must mint fresh ID[1]");
        let contents = page_content_strings(&out);
        assert!(contents[0].contains("EncPage-2"), "{label} page 1 content");
        assert!(contents[1].contains("EncPage-1"), "{label} page 2 content");
    }

    // Non-empty user password refuses without publishing.
    let err = page_structure_bytes(PageStructureEdit::Reorder(&[2, 1]), &[&r3_locked])
        .err()
        .expect("locked R3 must refuse without password");
    assert_eq!(
        err.downcast_ref::<NativeError>().map(|e| e.code),
        Some(NativeErrorCode::NeedsPassword)
    );

    // Explicit unlock keeps the source ID pair byte-identical; subsequent edit refreshes ID[1].
    let in_path = temp_pdf_path("id-r3-locked-in");
    let unlocked_path = temp_pdf_path("id-r3-unlocked-out");
    write(&in_path, &r3_locked).unwrap();
    write_decrypted_pdf_with_password(&in_path, &unlocked_path, Some("user-secret")).unwrap();
    let unlocked_bytes = read(&unlocked_path).unwrap();
    let unlocked_doc = Document::load_mem(&unlocked_bytes).unwrap();
    let unlocked_ids = unlocked_doc.trailer.get(b"ID").unwrap().as_array().unwrap();
    assert_eq!(unlocked_ids[0].as_str().unwrap(), expected_id0.as_slice());
    assert_eq!(unlocked_ids[1].as_str().unwrap(), original_id1.as_slice());
    let edited =
        page_structure_bytes(PageStructureEdit::Reorder(&[2, 1]), &[&unlocked_bytes]).unwrap();
    let (edited_id0, edited_id1) =
        assert_hex_trailer_id_pair(&Document::load_mem(&edited.data).unwrap());
    assert_eq!(edited_id0, expected_id0);
    assert_ne!(edited_id1, original_id1);
    let _ = remove_file(&in_path);
    let _ = remove_file(&unlocked_path);
    let _ = remove_file(decrypt_outcome_sidecar_path(&unlocked_path));
}

#[test]
fn page_edits_keep_incomplete_and_overlong_destinations_on_kept_pages() {
    let shapes: Vec<Vec<Object>> = vec![
        vec![],
        vec!["XYZ".into()],
        vec!["XYZ".into(), 10.into()],
        vec!["FitH".into()],
        vec!["Fit".into(), 0.into()],
        vec!["XYZ".into(), 0.into(), 70.into(), 0.into(), 0.into()],
    ];
    let (mut doc, _, p1, p2) = ws09_two_page_doc();
    let links = shapes
        .iter()
        .map(|shape| {
            doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Link",
                "Rect" => vec![0.into(), 0.into(), 9.into(), 9.into()],
                "Dest" => [vec![Object::Reference(p2)], shape.clone()].concat(),
            })
            .into()
        })
        .collect::<Vec<Object>>();
    doc.get_dictionary_mut(p1).unwrap().set("Annots", links);
    let bytes = ws09_save(&mut doc);

    let moved = page_structure_bytes(PageStructureEdit::Reorder(&[2, 1]), &[&bytes]).unwrap();
    let out = Document::load_mem(&moved.data).unwrap();
    let pages = out.get_pages();
    let destinations = out
        .get_dictionary(pages[&2])
        .unwrap()
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|link| out.dereference(link).unwrap().1.as_dict().unwrap())
        .map(|link| link.get(b"Dest").ok().and_then(|dest| dest.as_array().ok()).cloned())
        .collect::<Vec<_>>();
    let expected = shapes
        .into_iter()
        .map(|shape| Some([vec![Object::Reference(pages[&1])], shape].concat()))
        .collect::<Vec<_>>();
    assert_eq!(destinations, expected);
}

#[test]
fn inline_links_follow_their_own_document_and_drop_removed_pages() {
    let source = || {
        let (mut doc, catalog, p1, p2) = ws09_two_page_doc();
        let link = |dest: Object| {
            Object::Dictionary(dictionary! {
                "Type" => "Annot", "Subtype" => "Link",
                "Rect" => vec![0.into(), 0.into(), 9.into(), 9.into()], "Dest" => dest,
            })
        };
        let explicit = Object::Array(vec![Object::Reference(p2), "Fit".into()]);
        doc.get_dictionary_mut(p1).unwrap().set(
            "Annots",
            vec![link(Object::string_literal("chapter")), link(explicit.clone())],
        );
        doc.get_dictionary_mut(catalog).unwrap().set(
            "Names",
            dictionary! {"Dests" => dictionary! {
                "Names" => vec![Object::string_literal("chapter"), explicit],
            }},
        );
        ws09_save(&mut doc)
    };
    let link_destinations = |out: &Document, page: u32| {
        out.get_dictionary(out.get_pages()[&page])
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|link| link.as_dict().unwrap().get(b"Dest").ok().cloned())
            .collect::<Vec<_>>()
    };

    // The same name in both files: the second file's link opens its own page.
    let (first, second) = (source(), source());
    let merged = page_structure_bytes(PageStructureEdit::Merge, &[&first, &second]).unwrap();
    let out = Document::load_mem(&merged.data).unwrap();
    let own = Some(Object::Array(vec![
        Object::Reference(out.get_pages()[&4]),
        "Fit".into(),
    ]));
    assert_eq!(link_destinations(&out, 3), [own.clone(), own]);
    assert_eq!(
        link_destinations(&out, 1)[0],
        Some(Object::string_literal("chapter"))
    );

    let deleted = delete_browser_pdf_pages(&first, &[2]).unwrap();
    let out = Document::load_mem(&deleted.data).unwrap();
    assert_eq!(link_destinations(&out, 1), [None, None]);
}

#[test]
fn page_edits_keep_the_structure_namespaces_their_elements_use() {
    let (mut doc, catalog, p1, _) = ws09_two_page_doc();
    let namespace = doc.add_object(dictionary! {
        "Type" => "Namespace", "NS" => Object::string_literal("http://iso.org/pdf2/ssn"),
    });
    let missing = doc.new_object_id();
    let root = doc.new_object_id();
    let element = doc.add_object(dictionary! {
        "Type" => "StructElem", "S" => "P", "P" => root, "Pg" => p1, "K" => 0, "NS" => namespace,
    });
    let nums = vec![0.into(), Object::Array(vec![element.into()])];
    doc.set_object(root, dictionary! {
        "Type" => "StructTreeRoot", "K" => element,
        "ParentTree" => dictionary! {"Nums" => nums},
        "Namespaces" => vec![Object::Reference(namespace), Object::Reference(missing)],
    });
    doc.get_dictionary_mut(p1).unwrap().set("StructParents", 0);
    doc.get_dictionary_mut(catalog).unwrap().set("StructTreeRoot", root);
    let bytes = ws09_save(&mut doc);

    let deleted = delete_browser_pdf_pages(&bytes, &[2]).unwrap();
    let out = Document::load_mem(&deleted.data).unwrap();
    let tree = out.catalog().unwrap().get_deref(b"StructTreeRoot", &out).unwrap();
    let tree = tree.as_dict().unwrap();
    let element = tree.get_deref(b"K", &out).unwrap().as_dict().unwrap();
    assert_eq!(
        tree.get(b"Namespaces").ok(),
        Some(&Object::Array(vec![element.get(b"NS").unwrap().clone()]))
    );
}

#[test]
fn page_edits_keep_fields_whose_actions_are_objects_of_their_own() {
    let (mut doc, catalog, p1, p2) = ws09_two_page_doc();
    let script = |doc: &mut Document, js: &str| {
        doc.add_object(dictionary! {"S" => "JavaScript", "JS" => Object::string_literal(js)})
    };
    let mut fields = Vec::new();
    for (page, name) in [(p1, "kept"), (p2, "other")] {
        let click = script(&mut doc, "app.beep()");
        let format = script(&mut doc, "AFNumber_Format(2)");
        let field = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal(name), "P" => page,
            "Rect" => vec![10.into(), 10.into(), 60.into(), 30.into()],
            "A" => click, "AA" => dictionary! {"F" => format},
        });
        doc.get_dictionary_mut(page).unwrap().set("Annots", vec![field.into()]);
        fields.push(field.into());
    }
    doc.get_dictionary_mut(catalog)
        .unwrap()
        .set("AcroForm", dictionary! {"Fields" => fields});
    let bytes = ws09_save(&mut doc);

    for (edited, count) in [
        (delete_browser_pdf_pages(&bytes, &[2]), 1),
        (extract_browser_pdf_pages(&bytes, &[1]), 1),
        (reorder_browser_pdf_pages(&bytes, &[2, 1]), 2),
    ] {
        let out = Document::load_mem(&edited.unwrap().data).unwrap();
        let form = out.catalog().unwrap().get_deref(b"AcroForm", &out).unwrap();
        let fields = form.as_dict().unwrap().get(b"Fields").unwrap();
        let fields = fields.as_array().unwrap();
        assert_eq!(fields.len(), count);
        for field in fields {
            let field = out.get_dictionary(field.as_reference().unwrap()).unwrap();
            let action = field.get_deref(b"A", &out).unwrap().as_dict().unwrap();
            assert_eq!(action.get(b"JS").unwrap().as_str().unwrap(), b"app.beep()");
            let events = field.get_deref(b"AA", &out).unwrap().as_dict().unwrap();
            let format = events.get_deref(b"F", &out).unwrap().as_dict().unwrap();
            assert_eq!(format.get(b"JS").unwrap().as_str().unwrap(), b"AFNumber_Format(2)");
        }
    }
}

#[test]
fn verify_releasing_sources_drops_source_dom_and_still_validates_output() {
    // Classic cross-reference table input with a copied content stream.
    let (mut doc, _, _, _) = ws09_two_page_doc();
    doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    let classic_bytes = ws09_save(&mut doc);
    let mut classic_sources = open_page_structure_sources([Ok((
        classic_bytes.as_slice(),
        classic_bytes.len() as u64,
    ))])
    .unwrap();
    let classic_subset =
        edit_page_structure(PageStructureEdit::Delete(&[2]), &classic_sources).unwrap();
    let classic_good = classic_subset.write(&classic_sources, Vec::new()).unwrap();
    let classic_shifted = write_document(
        &classic_subset.document,
        |id| {
            classic_subset
                .raw(&classic_sources, id)
                .map(|(source, offset, len)| (source, offset + 1, len))
        },
        |_, _, _| None,
        Vec::new(),
    )
    .unwrap();
    let mut classic_bad_header = classic_good.clone();
    classic_bad_header[0] ^= 0xff;
    let classic_truncated = classic_good[..classic_good.len() - 2].to_vec();

    assert!(!classic_sources[0].document.objects.is_empty());
    classic_subset
        .verify_releasing_sources(
            &mut classic_sources,
            &classic_good.as_slice(),
            classic_good.len() as u64,
        )
        .unwrap();
    assert!(classic_sources[0].document.objects.is_empty());
    assert!(classic_sources[0].reals_ref().is_empty());

    for (label, faulty) in [
        ("classic shifted copied stream", classic_shifted),
        ("classic damaged header", classic_bad_header),
        ("classic truncated before %%EOF", classic_truncated),
    ] {
        let mut fresh_sources = open_page_structure_sources([Ok((
            classic_bytes.as_slice(),
            classic_bytes.len() as u64,
        ))])
        .unwrap();
        assert!(!fresh_sources[0].document.objects.is_empty());
        assert!(
            classic_subset
                .verify_releasing_sources(&mut fresh_sources, &faulty.as_slice(), faulty.len() as u64)
                .is_err(),
            "{label} was not caught"
        );
        assert!(fresh_sources[0].document.objects.is_empty());
        assert!(fresh_sources[0].reals_ref().is_empty());
    }

    // Packed object-stream input (`packed_document(3)`): verifies stream-end
    // sampling and packed object verification after source DOM release.
    let packed_bytes = packed_document(3);
    let mut packed_sources = open_page_structure_sources([Ok((
        packed_bytes.as_slice(),
        packed_bytes.len() as u64,
    ))])
    .unwrap();
    let packed_subset =
        edit_page_structure(PageStructureEdit::extract(&[1, 3]), &packed_sources).unwrap();
    let packed_good = packed_subset.write(&packed_sources, Vec::new()).unwrap();
    let write_packed_variant = |document: &Document, shift: u64| {
        write_like_sources(
            document,
            true,
            |id| {
                packed_subset
                    .raw(&packed_sources, id)
                    .map(|(source, offset, len)| (source, offset + shift, len))
            },
            |_, _, _| None,
            Vec::new(),
        )
        .unwrap()
    };
    let packed_shifted = write_packed_variant(&packed_subset.document, 1);
    let mut packed_missing_obj = packed_subset.document.clone();
    let dropped_packed_id = *packed_missing_obj
        .objects
        .iter()
        .find(|(_, object)| matches!(object, Object::Dictionary(dict) if dict.has(b"Border")))
        .unwrap()
        .0;
    packed_missing_obj.objects.remove(&dropped_packed_id);
    let packed_missing_obj_bytes = write_packed_variant(&packed_missing_obj, 0);
    let packed_truncated = packed_good[..packed_good.len() - 2].to_vec();

    assert!(!packed_sources[0].document.objects.is_empty());
    packed_subset
        .verify_releasing_sources(
            &mut packed_sources,
            &packed_good.as_slice(),
            packed_good.len() as u64,
        )
        .unwrap();
    assert!(packed_sources[0].document.objects.is_empty());
    assert!(packed_sources[0].reals_ref().is_empty());

    for (label, faulty) in [
        ("packed shifted copied stream end", packed_shifted),
        ("packed omitted object", packed_missing_obj_bytes),
        ("packed truncated before %%EOF", packed_truncated),
    ] {
        let mut fresh_sources = open_page_structure_sources([Ok((
            packed_bytes.as_slice(),
            packed_bytes.len() as u64,
        ))])
        .unwrap();
        assert!(!fresh_sources[0].document.objects.is_empty());
        assert!(
            packed_subset
                .verify_releasing_sources(&mut fresh_sources, &faulty.as_slice(), faulty.len() as u64)
                .is_err(),
            "{label} was not caught"
        );
        assert!(fresh_sources[0].document.objects.is_empty());
        assert!(fresh_sources[0].reals_ref().is_empty());
    }
}

#[test]
fn form_page_edits_preserve_catalog_key_order_with_shared_widgets_opt_and_co() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let p1_id = doc.new_object_id();
    let p2_id = doc.new_object_id();
    let p3_id = doc.new_object_id();
    let opt_id = doc.add_object(Object::Array(vec![
        Object::string_literal("First"),
        Object::string_literal("Second"),
        Object::string_literal("Third"),
    ]));
    let shared_widget = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Rect" => vec![0.into(), 0.into(), 40.into(), 12.into()],
    });
    let p2_widget = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "P" => p2_id,
        "Rect" => vec![0.into(), 20.into(), 40.into(), 32.into()],
    });
    let p3_widget = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "P" => p3_id,
        "Rect" => vec![0.into(), 40.into(), 40.into(), 52.into()],
    });
    let radio_group = doc.add_object(dictionary! {
        "FT" => "Btn",
        "Ff" => 32768,
        "T" => Object::string_literal("choice_group"),
        "Opt" => opt_id,
        "Kids" => vec![
            Object::Reference(shared_widget),
            Object::Reference(p2_widget),
            Object::Reference(p3_widget),
        ],
    });
    for kid in [shared_widget, p2_widget, p3_widget] {
        doc.get_dictionary_mut(kid)
            .unwrap()
            .set("Parent", radio_group);
    }
    let calc_field = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "P" => p1_id,
        "T" => Object::string_literal("total"),
        "V" => Object::string_literal("42"),
        "Rect" => vec![50.into(), 0.into(), 100.into(), 12.into()],
    });
    let dropped_field = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "P" => p3_id,
        "T" => Object::string_literal("dropped"),
        "Rect" => vec![50.into(), 40.into(), 100.into(), 52.into()],
    });
    let content = doc.add_object(Stream::new(dictionary! {}, b"q Q".to_vec()));
    doc.set_object(
        p1_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content,
            "Annots" => vec![Object::Reference(shared_widget), Object::Reference(calc_field)],
        },
    );
    doc.set_object(
        p2_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content,
            "Annots" => vec![Object::Reference(shared_widget), Object::Reference(p2_widget)],
        },
    );
    doc.set_object(
        p3_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content,
            "Annots" => vec![Object::Reference(p3_widget), Object::Reference(dropped_field)],
        },
    );
    doc.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Count" => 3,
            "Kids" => vec![Object::Reference(p1_id), Object::Reference(p2_id), Object::Reference(p3_id)],
        },
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => dictionary! {
            "Fields" => vec![
                Object::Reference(radio_group),
                Object::Reference(calc_field),
                Object::Reference(dropped_field),
            ],
            "CO" => vec![
                Object::Reference(calc_field),
                Object::Reference(dropped_field),
                Object::Reference(calc_field),
            ],
        },
        "Lang" => Object::string_literal("en-US"),
    });
    doc.trailer.set("Root", catalog_id);
    let bytes = ws09_save(&mut doc);

    let edits: [(&str, PageStructureEdit<'_>); 3] = [
        ("extract", PageStructureEdit::extract(&[1, 2])),
        ("delete", PageStructureEdit::Delete(&[3])),
        ("reorder", PageStructureEdit::Reorder(&[2, 1, 3])),
    ];
    for (label, edit) in edits {
        let sources =
            open_page_structure_sources([Ok((bytes.as_slice(), bytes.len() as u64))]).unwrap();
        let subset = edit_page_structure(edit, &sources).unwrap();
        let written = subset.write(&sources, Vec::new()).unwrap();
        let reopened = Document::load_mem(&written).unwrap();
        let catalog = reopened.catalog().unwrap();
        let keys: Vec<&[u8]> = catalog.iter().map(|(k, _)| k.as_slice()).collect();
        let acro_pos = keys
            .iter()
            .position(|&k| k == b"AcroForm")
            .expect("AcroForm must remain in catalog");
        let lang_pos = keys
            .iter()
            .position(|&k| k == b"Lang")
            .expect("Lang must remain in catalog");
        assert!(
            acro_pos < lang_pos,
            "{label}: AcroForm key must stay before Lang in catalog (got {keys:?})"
        );
        let acro = catalog.get(b"AcroForm").unwrap().as_dict().unwrap();
        let co = acro.get(b"CO").unwrap().as_array().unwrap();
        let expected_co_len = if label == "reorder" { 3 } else { 2 };
        assert_eq!(co.len(), expected_co_len, "{label}: duplicate /CO entries");
        assert_eq!(co[0], co[co.len() - 1], "{label}: duplicate /CO must point to same field");
        let fields = acro.get(b"Fields").unwrap().as_array().unwrap();
        let group = reopened.resolved(&fields[0]).unwrap().as_dict().unwrap();
        let group_keys: Vec<&[u8]> = group.iter().map(|(k, _)| k.as_slice()).collect();
        let opt_pos = group_keys.iter().position(|&k| k == b"Opt").unwrap();
        let kids_pos = group_keys.iter().position(|&k| k == b"Kids").unwrap();
        assert!(
            opt_pos < kids_pos,
            "{label}: /Opt key order must stay before /Kids (got {group_keys:?})"
        );
    }
}

fn build_raw_pdf_objects(objects: &[(u32, &[u8])], root: u32) -> Vec<u8> {
    let max_id = objects.iter().map(|(id, _)| *id).max().unwrap_or(0);
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets: BTreeMap<u32, usize> = BTreeMap::new();
    for &(id, body) in objects {
        offsets.insert(id, pdf.len());
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max_id + 1).as_bytes());
    for id in 1..=max_id {
        if let Some(&off) = offsets.get(&id) {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        } else {
            pdf.extend_from_slice(b"0000000000 65535 f \n");
        }
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {root} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            max_id + 1
        )
        .as_bytes(),
    );
    pdf
}

#[test]
fn written_files_keep_first_of_duplicate_keys_across_page_ops_and_save() {
    use crate::structure::{execute, Operation};

    // 1. Page 1 has duplicate /Contents (first = printed text, second = empty),
    //    duplicate /Annots (first = stamp note, second = empty),
    //    and duplicate /Resources (first = Font F1, second = empty).
    let printed = b"BT /F1 12 Tf 10 10 Td (FIRST_PAGE_TEXT) Tj ET";
    let empty = b"";
    let page2_text = b"BT /F1 12 Tf 10 10 Td (SECOND_PAGE) Tj ET";
    let obj4 = [
        format!("<< /Length {} >>\nstream\n", printed.len()).as_bytes(),
        printed.as_slice(),
        b"\nendstream",
    ]
    .concat();
    let obj5 = [
        format!("<< /Length {} >>\nstream\n", empty.len()).as_bytes(),
        empty.as_slice(),
        b"\nendstream",
    ]
    .concat();
    let obj8 = [
        format!("<< /Length {} >>\nstream\n", page2_text.len()).as_bytes(),
        page2_text.as_slice(),
        b"\nendstream",
    ]
    .concat();
    let dup_page_pdf = build_raw_pdf_objects(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R /Pages 9 0 R >>"),
            (2, b"<< /Type /Pages /Count 2 /Kids [3 0 R 7 0 R] /Kids [7 0 R] >>"),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] \
                   /Contents 4 0 R /Contents 5 0 R \
                   /Annots [6 0 R] /Annots [] \
                   /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> \
                   /Resources << >> >>",
            ),
            (4, &obj4),
            (5, &obj5),
            (
                6,
                b"<< /Type /Annot /Subtype /Text /Rect [10 10 30 30] /Contents (FIRST_NOTE) >>",
            ),
            (
                7,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 8 0 R \
                   /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>",
            ),
            (8, &obj8),
            (9, b"<< /Type /Pages /Count 1 /Kids [7 0 R] >>"),
        ],
        1,
    );

    let assert_page1_kept_first = |label: &str, written: &[u8], expected_pages: usize| {
        let doc = Document::load_mem(written).unwrap_or_else(|e| panic!("{label}: {e}"));
        let pages = doc.get_pages();
        assert_eq!(pages.len(), expected_pages, "{label}: page count");
        let p1_id = pages[&1];
        let content = doc.get_page_content(p1_id);
        assert!(
            content.windows(b"FIRST_PAGE_TEXT".len()).any(|w| w == b"FIRST_PAGE_TEXT"),
            "{label}: lost first /Contents stream"
        );
        let p1 = doc.get_dictionary(p1_id).unwrap();
        let annots = p1.get_deref(b"Annots", &doc).unwrap().as_array().unwrap();
        assert_eq!(annots.len(), 1, "{label}: lost first /Annots entry");
        let annot = doc.resolved(&annots[0]).unwrap().as_dict().unwrap();
        assert_eq!(
            annot.get(b"Contents").unwrap().as_str().unwrap(),
            b"FIRST_NOTE",
            "{label}: wrong annotation contents"
        );
        let res = p1.get_deref(b"Resources", &doc).unwrap().as_dict().unwrap();
        assert!(res.has(b"Font"), "{label}: lost first /Resources /Font");
    };

    // Extract page 1
    let extracted = extract_browser_pdf_pages(&dup_page_pdf, &[1]).unwrap();
    assert_page1_kept_first("extract", &extracted.data, 1);

    // Delete page 2
    let deleted = page_structure_bytes(PageStructureEdit::Delete(&[2]), &[&dup_page_pdf]).unwrap();
    assert_page1_kept_first("delete", &deleted.data, 1);

    // Merge with itself
    let merged =
        page_structure_bytes(PageStructureEdit::Merge, &[&dup_page_pdf, &dup_page_pdf]).unwrap();
    assert_page1_kept_first("merge", &merged.data, 4);

    let mut rewritten = Vec::new();
    execute(&Operation::Rewrite, &[&dup_page_pdf], &mut rewritten).unwrap();
    assert_page1_kept_first("rewrite", &rewritten, 2);

    // Viewer display slice agrees with writer on the first /Contents, /Pages, /Kids, /Resources.
    let slice = evb_pdf_reader::pdf_source::viewer::slice::read_viewer_page_slice(
        dup_page_pdf.as_slice(),
        dup_page_pdf.len() as u64,
        1,
        1024 * 1024,
    )
    .unwrap();
    assert!(
        slice.windows(b"FIRST_PAGE_TEXT".len()).any(|w| w == b"FIRST_PAGE_TEXT"),
        "display slice must also take the first /Contents"
    );
}

#[test]
fn written_files_refuse_streams_without_endstream_including_endobject_prefix() {
    use crate::structure::{execute, Operation};

    // Fixture A: stream with a wrong /Length, no `endstream`, and a multiline string
    // whose line begins with `endobject` followed by more printed text and real `endobj`.
    let body_a = b"BT (line1\nendobject\nline2_MUST_NOT_BE_TRUNCATED) Tj ET";
    let stream_a = [b"<< /Length 9999 >>\nstream\n".as_slice(), body_a.as_slice()].concat();
    let pdf_endobject = build_raw_pdf_objects(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>"),
            (2, b"<< /Type /Pages /Count 2 /Kids [3 0 R 5 0 R] >>"),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << >> >>",
            ),
            (4, &stream_a),
            (
                5,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> >>",
            ),
        ],
        1,
    );

    // Fixture B: stream with indirect /Length, missing `endstream`, `endobject` inside
    // content, and a subsequent object 6 that must never be swallowed.
    let body_b = b"BT (line1\nendobject\nline2) Tj ET";
    let stream_b = [b"<< /Length 6 0 R >>\nstream\n".as_slice(), body_b.as_slice()].concat();
    let pdf_indirect_missing_endstream = build_raw_pdf_objects(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>"),
            (2, b"<< /Type /Pages /Count 2 /Kids [3 0 R 5 0 R] >>"),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << >> >>",
            ),
            (4, &stream_b),
            (
                5,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> >>",
            ),
            (6, b"9999"),
        ],
        1,
    );

    for (label, pdf) in [
        ("endobject-direct-length", &pdf_endobject),
        ("endobject-indirect-length", &pdf_indirect_missing_endstream),
    ] {
        assert!(
            extract_browser_pdf_pages(pdf, &[1]).is_err(),
            "{label}: Extract must refuse missing endstream"
        );
        assert!(
            page_structure_bytes(PageStructureEdit::Delete(&[2]), &[pdf.as_slice()]).is_err(),
            "{label}: Delete must refuse missing endstream"
        );
        assert!(
            page_structure_bytes(
                PageStructureEdit::Merge,
                &[pdf.as_slice(), pdf.as_slice()],
            )
            .is_err(),
            "{label}: Merge must refuse missing endstream"
        );
        assert!(
            execute(&Operation::Rewrite, &[pdf.as_slice()], &mut Vec::new()).is_err(),
            "{label}: Rewrite must refuse missing endstream"
        );
        assert!(
            execute(
                &Operation::OptimizeRewrite { recompress: true },
                &[pdf.as_slice()],
                &mut Vec::new(),
            )
            .is_err(),
            "{label}: OptimizeRewrite must refuse missing endstream"
        );
        // Display path must recover the full stream without truncating at `endobject`.
        let slice = evb_pdf_reader::pdf_source::viewer::slice::read_viewer_page_slice(
            pdf.as_slice(),
            pdf.len() as u64,
            1,
            1024 * 1024,
        )
        .unwrap_or_else(|e| panic!("{label}: display slice should recover: {e}"));
        assert!(
            slice
                .windows(b"line2".len())
                .any(|w| w == b"line2"),
            "{label}: display slice must not truncate at endobject prefix"
        );
    }
}

#[test]
fn subset_answers_drop_removed_action_targets_without_broadening_reset() {
    let input = include_bytes!("../../../../tests/fixtures/electron/pdf-preservation/forms.pdf");
    let mut doc = Document::load_mem(input).unwrap();
    let page = doc.get_pages()[&1];
    let form = doc.catalog().unwrap().get(b"AcroForm").unwrap().as_reference().unwrap();
    let mut fields = doc.get_dictionary(form).unwrap().get(b"Fields").unwrap().as_array().unwrap().clone();
    let mut annots = doc.get_dictionary(page).unwrap().get(b"Annots").unwrap().as_array().unwrap().clone();
    for targets in [vec![fields[1].clone()], fields.clone()] {
        let targets = doc.add_object(Object::Array(targets));
        let button = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Btn", "Ff" => 65536,
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()], "P" => page,
            "T" => Object::string_literal(format!("reset{}", fields.len())),
            "A" => dictionary! { "S" => "ResetForm", "Fields" => targets },
        });
        annots.push(button.into());
        fields.push(button.into());
    }
    doc.get_dictionary_mut(page).unwrap().set("Annots", annots);
    doc.get_dictionary_mut(form).unwrap().set("Fields", fields);
    let bytes = ws09_save(&mut doc);
    for result in [delete_browser_pdf_pages(&bytes, &[2]), extract_browser_pdf_pages(&bytes, &[1])] {
        let out = Document::load_mem(&result.unwrap().data).unwrap();
        assert!(!out.objects.values().any(|o| o.as_dict().ok().and_then(|d| d.get(b"V").ok())
            .and_then(pdf_string_to_text).as_deref() == Some("REMOVED-SECRET")));
        let form = out.resolved(out.catalog().unwrap().get(b"AcroForm").unwrap()).unwrap().as_dict().unwrap();
        let fields = form.get(b"Fields").unwrap().as_array().unwrap();
        let button = |i: usize| out.resolved(&fields[i]).unwrap().as_dict().unwrap();
        assert!(!button(1).has(b"A"));
        let action = out.resolved(button(2).get(b"A").unwrap()).unwrap().as_dict().unwrap();
        let targets = out.resolved(action.get(b"Fields").unwrap()).unwrap().as_array().unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(pdf_string_to_text(&targets[0]).as_deref(), Some("retained"));
    }
}

#[test]
fn subset_answers_refuse_xfa_subsets_even_with_an_imported_blank_leaf() {
    let input = include_bytes!("../../tests/fixtures/ws03/forms-xfa.pdf");
    for result in [delete_browser_pdf_pages(input, &[2]), extract_browser_pdf_pages(input, &[1])] {
        assert!(result.err().is_some_and(|e| e.to_string().contains("XFA")), "must refuse to carry omitted XFA answers");
    }
    reorder_browser_pdf_pages(input, &[2, 1]).unwrap();
    let mut doc = Document::load_mem(input).unwrap();
    let tree = doc.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap();
    let blank = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => tree, "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()]
    });
    let root = doc.get_dictionary_mut(tree).unwrap();
    root.get_mut(b"Kids").unwrap().as_array_mut().unwrap().push(blank.into());
    root.set("Count", 3);
    let bytes = ws09_save(&mut doc);
    extract_browser_pdf_pages(&bytes, &[1, 2, 3]).unwrap();
    for result in [delete_browser_pdf_pages(&bytes, &[3]), extract_browser_pdf_pages(&bytes, &[1, 2])] {
        assert!(result.err().is_some_and(|e| e.to_string().contains("XFA")));
    }
}

fn subset_family() -> (Document, ObjectId, ObjectId, ObjectId) {
    let (mut doc, catalog, first, second) = ws09_two_page_doc();
    let parent = doc.new_object_id();
    let [live, gone] = [first, second].map(|page| {
        let widget = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "P" => page, "Parent" => parent,
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
        });
        doc.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(widget)]);
        widget
    });
    doc.set_object(parent, dictionary! {
        "T" => Object::string_literal("group"), "FT" => "Tx",
        "Kids" => vec![Object::Reference(live), Object::Reference(gone)],
    });
    doc.get_dictionary_mut(catalog).unwrap().set("AcroForm", dictionary! {
        "Fields" => vec![Object::Reference(parent)],
    });
    (doc, parent, live, gone)
}

fn subset_group(out: &Document) -> &Dictionary {
    let form = out.resolved(out.catalog().unwrap().get(b"AcroForm").unwrap()).unwrap().as_dict().unwrap();
    let fields = form.get(b"Fields").unwrap().as_array().unwrap();
    out.resolved(&fields[0]).unwrap().as_dict().unwrap()
}

#[test]
fn subset_answers_refuse_independently_reachable_payloads_unless_shared() {
    for key in ["V", "DV", "RV", "AP"] {
        let (mut doc, _, live, gone) = subset_family();
        let payload = if key == "AP" {
            doc.add_object(Stream::new(Dictionary::new(), b"(private) Tj".to_vec()))
        } else {
            doc.add_object(Object::string_literal("private"))
        };
        let value = if key == "AP" {
            Object::Dictionary(dictionary! { "N" => payload })
        } else {
            Object::Reference(payload)
        };
        doc.catalog_mut().unwrap().set("Extra", payload);
        for (id, name) in [(live, "live"), (gone, "gone")] {
            doc.get_dictionary_mut(id).unwrap().set("T", Object::string_literal(name));
        }
        doc.get_dictionary_mut(gone).unwrap().set(key, value.clone());
        let bytes = ws09_save(&mut doc);
        for result in [delete_browser_pdf_pages(&bytes, &[2]), extract_browser_pdf_pages(&bytes, &[1])] {
            assert!(result.err().is_some_and(|e| e.to_string().contains("Cannot omit form answers")), "{key}");
        }
        doc.get_dictionary_mut(live).unwrap().set(key, value);
        extract_browser_pdf_pages(&ws09_save(&mut doc), &[1]).unwrap();
    }
}

#[test]
fn subset_answers_clear_only_an_omitted_radio_choice() {
    let (mut doc, parent, live, gone) = subset_family();
    let field = doc.get_dictionary_mut(parent).unwrap();
    field.set("FT", "Btn");
    field.set("Ff", 32768);
    field.set("V", "B");
    field.set("DV", "B");
    for (id, option, state) in [(live, "A", "Off"), (gone, "B", "B")] {
        let off = doc.add_object(Stream::new(Dictionary::new(), vec![]));
        let on = doc.add_object(Stream::new(Dictionary::new(), b"0 0 m".to_vec()));
        let widget = doc.get_dictionary_mut(id).unwrap();
        widget.set("AS", state);
        widget.set("AP", dictionary! { "N" => dictionary! { "Off" => off, option => on } });
    }
    let bytes = ws09_save(&mut doc);
    for (page, expected) in [(2, "B"), (1, "Off")] {
        let out = Document::load_mem(&extract_browser_pdf_pages(&bytes, &[page]).unwrap().data).unwrap();
        let group = subset_group(&out);
        for key in [b"V".as_slice(), b"DV"] {
            assert_eq!(group.get(key).and_then(Object::as_name).unwrap_or(b"Off"), expected.as_bytes());
        }
        let kid = &group.get(b"Kids").unwrap().as_array().unwrap()[0];
        assert_eq!(out.resolved(kid).unwrap().as_dict().unwrap().get(b"AS").unwrap().as_name().unwrap(), expected.as_bytes());
    }
    let outer = doc.add_object(dictionary! {
        "T" => Object::string_literal("outer"), "FT" => "Btn", "Ff" => 32768,
        "Kids" => vec![Object::Reference(parent)],
    });
    let group = doc.get_dictionary_mut(parent).unwrap();
    group.remove(b"FT");
    group.remove(b"Ff");
    group.set("Parent", outer);
    doc.catalog_mut().unwrap().get_mut(b"AcroForm").unwrap().as_dict_mut().unwrap()
        .set("Fields", vec![Object::Reference(outer)]);
    let bytes = ws09_save(&mut doc);
    for (page, expected) in [(2, "B"), (1, "Off")] {
        let out = Document::load_mem(&extract_browser_pdf_pages(&bytes, &[page]).unwrap().data).unwrap();
        let child = &subset_group(&out).get(b"Kids").unwrap().as_array().unwrap()[0];
        let group = out.resolved(child).unwrap().as_dict().unwrap();
        for key in [b"V".as_slice(), b"DV"] {
            assert_eq!(group.get(key).and_then(Object::as_name).unwrap_or(b"Off"), expected.as_bytes());
        }
    }
    for key in [b"V".as_slice(), b"DV"] {
        doc.get_dictionary_mut(parent).unwrap().remove(key);
        doc.get_dictionary_mut(outer).unwrap().set(key.to_vec(), "B");
    }
    for overridden in [false, true] {
        if overridden {
            doc.get_dictionary_mut(parent).unwrap().set("V", "A");
            doc.get_dictionary_mut(live).unwrap().set("AS", "A");
        }
        let bytes = ws09_save(&mut doc);
        for page in [1, 2] {
            let out = Document::load_mem(&extract_browser_pdf_pages(&bytes, &[page]).unwrap().data).unwrap();
            let outer = subset_group(&out);
            let group = out.resolved(&outer.get(b"Kids").unwrap().as_array().unwrap()[0]).unwrap().as_dict().unwrap();
            assert!(!group.has(b"AS"));
            let widget = out.resolved(&group.get(b"Kids").unwrap().as_array().unwrap()[0]).unwrap().as_dict().unwrap();
            assert_eq!(outer.get(b"DV").and_then(Object::as_name).ok(), (page == 2).then_some(b"B".as_slice()));
            if overridden { assert!(!outer.has(b"V")); }
            if page == 1 && overridden {
                assert_eq!(group.get(b"V").unwrap().as_name().unwrap(), b"A");
                assert_eq!(widget.get(b"AS").unwrap().as_name().unwrap(), b"A");
            } else if !overridden {
                assert_eq!(outer.get(b"V").and_then(Object::as_name).ok(), (page == 2).then_some(b"B".as_slice()));
                assert_eq!(widget.get(b"AS").unwrap().as_name().unwrap(), if page == 2 { b"B".as_slice() } else { b"Off" });
            }
        }
    }

    // A sibling still uses the ancestor's A, but the child selected B.
    let first = doc.get_pages()[&1];
    let mut sibling = doc.get_dictionary(live).unwrap().clone();
    sibling.set("Parent", outer);
    sibling.set("T", Object::string_literal("sibling"));
    sibling.set("AS", "A");
    let sibling = doc.add_object(sibling);
    doc.get_dictionary_mut(first).unwrap().get_mut(b"Annots").unwrap().as_array_mut().unwrap().push(sibling.into());
    doc.get_dictionary_mut(outer).unwrap().get_mut(b"Kids").unwrap().as_array_mut().unwrap().push(sibling.into());
    doc.get_dictionary_mut(live).unwrap().set("AS", "Off");
    for key in [b"V".as_slice(), b"DV"] {
        doc.get_dictionary_mut(outer).unwrap().set(key.to_vec(), "A");
        doc.get_dictionary_mut(parent).unwrap().set(key.to_vec(), "B");
    }
    let bytes = ws09_save(&mut doc);
    for result in [delete_browser_pdf_pages(&bytes, &[2]), extract_browser_pdf_pages(&bytes, &[1])] {
        let out = Document::load_mem(&result.unwrap().data).unwrap();
        let outer = subset_group(&out);
        let children = outer.get(b"Kids").unwrap().as_array().unwrap();
        let group = out.resolved(&children[0]).unwrap().as_dict().unwrap();
        let sibling = out.resolved(&children[1]).unwrap().as_dict().unwrap();
        let widget = out.resolved(&group.get(b"Kids").unwrap().as_array().unwrap()[0]).unwrap().as_dict().unwrap();
        for key in [b"V".as_slice(), b"DV"] {
            assert_eq!(outer.get(key).unwrap().as_name().unwrap(), b"A");
            assert_eq!(group.get(key).unwrap().as_name().unwrap(), b"Off");
            assert!(!sibling.has(key));
        }
        assert_eq!(widget.get(b"AS").unwrap().as_name().unwrap(), b"Off");
        assert_eq!(sibling.get(b"AS").unwrap().as_name().unwrap(), b"A");
    }
}

#[test]
fn subset_answers_keep_only_inherited_values_used_on_the_remaining_page() {
    let (mut doc, parent, live, gone) = subset_family();
    doc.get_dictionary_mut(parent).unwrap().set("V", Object::string_literal("inherited"));
    doc.get_dictionary_mut(live).unwrap().set("T", Object::string_literal("live"));
    doc.get_dictionary_mut(live).unwrap().set("V", Object::string_literal("own"));
    doc.get_dictionary_mut(gone).unwrap().set("T", Object::string_literal("gone"));
    let bytes = ws09_save(&mut doc);
    for (page, expected) in [(2, Some("inherited")), (1, None)] {
        let out = Document::load_mem(&extract_browser_pdf_pages(&bytes, &[page]).unwrap().data).unwrap();
        let group = subset_group(&out);
        assert_eq!(group.get(b"V").ok().and_then(pdf_string_to_text).as_deref(), expected);
        if page == 1 {
            let kid = &group.get(b"Kids").unwrap().as_array().unwrap()[0];
            assert_eq!(out.resolved(kid).unwrap().as_dict().unwrap().get(b"V").ok().and_then(pdf_string_to_text).as_deref(), Some("own"));
        }
    }
}

#[test]
fn subset_answers_resolve_names_aliases_and_exclusions_to_remaining_fields() {
    for kind in ["ResetForm", "SubmitForm"] {
        for mode in ["reference", "name", "alias"] {
            let (mut doc, parent, live, gone) = subset_family();
            let page = doc.get_pages()[&1];
            let other = doc.add_object(doc.get_dictionary(live).unwrap().clone());
            for (id, name) in [(live, "live"), (gone, "gone"), (other, "other")] {
                doc.get_dictionary_mut(id).unwrap().set("T", Object::string_literal(name));
            }
            doc.get_dictionary_mut(parent).unwrap().get_mut(b"Kids").unwrap().as_array_mut().unwrap().push(other.into());
            let mut annots = vec![Object::Reference(live), Object::Reference(other)];
            for (exclude, mixed) in [(true, false), (true, true), (false, false), (false, true)] {
                let mut targets = vec![match mode {
                    "name" => Object::string_literal("group.gone"),
                    "alias" => Object::Reference(doc.add_object(Object::Reference(gone))),
                    _ => Object::Reference(gone),
                }];
                if mixed {
                    targets.push(Object::string_literal("group.live"));
                }
                let fields = doc.add_object(Object::Array(targets));
                let flags = i64::from(exclude) + if kind == "SubmitForm" { 4 } else { 0 };
                let link = doc.add_object(dictionary! {
                    "Type" => "Annot", "Subtype" => "Link", "P" => page,
                    "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                    "A" => dictionary! { "S" => kind, "Fields" => fields, "Flags" => flags,
                        "F" => Object::string_literal("https://example.org/form") },
                });
                annots.push(link.into());
            }
            doc.get_dictionary_mut(page).unwrap().set("Annots", annots);
            let bytes = ws09_save(&mut doc);
            let out = Document::load_mem(&extract_browser_pdf_pages(&bytes, &[1]).unwrap().data).unwrap();
            let links = out.get_dictionary(out.get_pages()[&1]).unwrap().get(b"Annots").unwrap().as_array().unwrap();
            assert_eq!(links.len(), 6);
            let live = links[0].as_reference().unwrap();
            let other = links[1].as_reference().unwrap();
            for (link, expected) in links[2..].iter().zip([vec![live, other], vec![other], vec![], vec![live]]) {
                let link = out.resolved(link).unwrap().as_dict().unwrap();
                if expected.is_empty() {
                    assert!(!link.has(b"A"), "{kind} {mode}");
                    continue;
                }
                let action = out.resolved(link.get(b"A").unwrap()).unwrap().as_dict().unwrap();
                assert_eq!(action.get(b"Flags").and_then(Object::as_i64).unwrap_or(0), if kind == "SubmitForm" { 4 } else { 0 });
                let fields = out.resolved(action.get(b"Fields").unwrap()).unwrap().as_array().unwrap();
                assert_eq!(fields, &expected.into_iter().map(Object::Reference).collect::<Vec<_>>(), "{kind} {mode}");
            }
        }
    }
}

#[test]
fn subset_answers_keep_a_complete_radio_group_without_appearances() {
    let (mut doc, parent, _, _) = subset_family();
    let field = doc.get_dictionary_mut(parent).unwrap();
    field.set("FT", "Btn");
    field.set("Ff", 32768);
    field.set("V", "B");
    field.set("DV", "A");
    doc.catalog_mut().unwrap().get_mut(b"AcroForm").unwrap().as_dict_mut().unwrap().set("NeedAppearances", true);
    let tree = doc.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap();
    let third = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => tree, "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
    });
    let root = doc.get_dictionary_mut(tree).unwrap();
    root.get_mut(b"Kids").unwrap().as_array_mut().unwrap().push(third.into());
    root.set("Count", 3);
    let result = delete_browser_pdf_pages(&ws09_save(&mut doc), &[3]).unwrap();
    let out = Document::load_mem(&result.data).unwrap();
    let group = subset_group(&out);
    assert_eq!(group.get(b"V").unwrap().as_name().unwrap(), b"B");
    assert_eq!(group.get(b"DV").unwrap().as_name().unwrap(), b"A");
    assert_eq!(group.get(b"Kids").unwrap().as_array().unwrap().len(), 2);
}

#[test]
fn subset_answers_disable_only_a_script_naming_the_removed_field() {
    let (mut doc, _, live, gone) = subset_family();
    doc.get_dictionary_mut(gone).unwrap().set("T", Object::string_literal("gone"));
    let widget = doc.get_dictionary_mut(live).unwrap();
    widget.set("T", Object::string_literal("live"));
    widget.set("V", Object::string_literal("saved total"));
    for (script, disabled) in [
        ("event.value = this.getField('group.gone').value", true),
        ("AFSimple_Calculate('SUM', new Array('group.live', 'group.gone'))", true),
        ("AFSimple_Calculate('SUM', 'group.live, group.gone')", true),
        ("AFSimple_Calculate('SUM', ['group.live'])", false),
        (r"event.value = this.getField('group.\x67one').value", true),
        ("event.value = this.getField('group.unknown').value", true),
    ] {
        doc.get_dictionary_mut(live).unwrap().set("AA", dictionary! {
            "C" => dictionary! { "S" => "JavaScript", "JS" => Object::string_literal(script) },
            "V" => dictionary! { "S" => "JavaScript", "JS" => Object::string_literal("event.rc = this.getField('group.live').value != 'gone'") },
        });
        let bytes = ws09_save(&mut doc);
        let sources = [SourcePdf::open(bytes.as_slice(), bytes.len() as u64).unwrap()];
        let subset = edit_page_structure(PageStructureEdit::extract(&[1]), &sources).unwrap();
        let report = serde_json::to_value(&subset.disabled_actions).unwrap();
        if disabled {
            assert_eq!(report, serde_json::json!([{"input": 0, "action": "calculation"}]), "{script}");
        } else {
            assert_eq!(report, serde_json::json!([]), "{script}");
        }
        let out = Document::load_mem(&subset.write(&sources, Vec::new()).unwrap()).unwrap();
        let kid = &subset_group(&out).get(b"Kids").unwrap().as_array().unwrap()[0];
        let widget = out.resolved(kid).unwrap().as_dict().unwrap();
        let events = widget.get(b"AA").unwrap().as_dict().unwrap();
        assert_eq!(events.has(b"C"), !disabled, "{script}");
        assert!(events.has(b"V"));
        assert_eq!(pdf_string_to_text(widget.get(b"V").unwrap()).unwrap(), "saved total");
    }
}

#[test]
fn split_subset_refuses_an_omitted_answer_reachable_from_the_catalog() {
    let (mut doc, _, live, gone) = subset_family();
    let answer = doc.add_object(Object::string_literal("private"));
    doc.catalog_mut().unwrap().set("Extra", answer);
    doc.get_dictionary_mut(gone).unwrap().set("V", answer);
    let first = ws09_split_instructions(&[(0, 200.0, 100.0)]);
    let bytes = ws09_save(&mut doc);
    let result = crate::split_pages::split_pages_bytes(&bytes, &first);
    assert!(result.err().is_some_and(|e| e.to_string().contains("Cannot omit form answers")));

    doc.get_dictionary_mut(live).unwrap().set("V", answer);
    let shared = crate::split_pages::split_pages_bytes(&ws09_save(&mut doc), &first).unwrap();
    let out = Document::load_mem(&shared.data).unwrap();
    let kid = &subset_group(&out).get(b"Kids").unwrap().as_array().unwrap()[0];
    let widget = out.resolved(kid).unwrap().as_dict().unwrap();
    assert_eq!(pdf_string_to_text(widget.get_deref(b"V", &out).unwrap()).as_deref(), Some("private"));
}

#[test]
fn split_subset_drops_unused_inherited_answers_and_refuses_an_append_that_keeps_them() {
    let (mut doc, parent, live, gone) = subset_family();
    doc.get_dictionary_mut(parent).unwrap().set("V", Object::string_literal("private"));
    doc.get_dictionary_mut(live).unwrap().set("T", Object::string_literal("live"));
    doc.get_dictionary_mut(live).unwrap().set("V", Object::string_literal("visible"));
    doc.get_dictionary_mut(gone).unwrap().set("T", Object::string_literal("gone"));
    let bytes = ws09_save(&mut doc);
    let first = ws09_split_instructions(&[(0, 200.0, 100.0)]);
    let split = crate::split_pages::split_pages_bytes(&bytes, &first).unwrap();
    let out = Document::load_mem(&split.data).unwrap();
    assert!(!subset_group(&out).has(b"V"));
    let mut source = SourcePdf::open_append_base(bytes.as_slice(), bytes.len() as u64).unwrap();
    let mut inc = source.take_append_base().unwrap();
    let instructions: SplitPagesFile = serde_json::from_slice(&first).unwrap();
    assert!(split_pages_incremental(&mut inc, Some(&source as StructuralSource), &instructions, &mut |_, _| Ok(())).unwrap().is_none());
}

#[test]
fn split_subset_refuses_xfa_but_preserves_a_complete_form() {
    let bytes = include_bytes!("../../tests/fixtures/ws03/forms-xfa.pdf");
    let first = ws09_split_instructions(&[(0, 200.0, 100.0)]);
    let all = ws09_split_instructions(&[(0, 200.0, 100.0), (1, 300.0, 120.0)]);
    let result = crate::split_pages::split_pages_bytes(bytes, &first);
    assert!(result.err().is_some_and(|e| e.to_string().contains("XFA")));
    let split = crate::split_pages::split_pages_bytes(bytes, &all).unwrap();
    let out = Document::load_mem(&split.data).unwrap();
    assert_eq!(crate::conformance::catalog_xfa_form(&out), Some("hybrid"));
}

#[test]
fn subset_answers_do_not_select_an_unselected_namesake() {
    let (mut doc, parent, live, gone) = subset_family();
    let field = doc.get_dictionary_mut(parent).unwrap();
    field.set("FT", "Btn");
    field.set("Ff", 32768);
    field.set("V", "A");
    for (id, state) in [(live, "Off"), (gone, "A")] {
        let on = doc.add_object(Stream::new(Dictionary::new(), b"0 0 m".to_vec()));
        let widget = doc.get_dictionary_mut(id).unwrap();
        widget.set("AS", state);
        widget.set("AP", dictionary! { "N" => dictionary! { "A" => on } });
    }
    let bytes = ws09_save(&mut doc);
    for page in [1, 2] {
        let out = Document::load_mem(&extract_browser_pdf_pages(&bytes, &[page]).unwrap().data).unwrap();
        assert_eq!(subset_group(&out).get(b"V").and_then(Object::as_name).ok(), (page == 2).then_some(b"A".as_slice()));
    }

    doc.get_dictionary_mut(live).unwrap().remove(b"AS");
    let other = doc.add_object(Stream::new(Dictionary::new(), b"0 0 m".to_vec()));
    let removed = doc.get_dictionary_mut(gone).unwrap();
    removed.set("AS", "Off");
    removed.set("AP", dictionary! { "N" => dictionary! { "B" => other } });
    let bytes = ws09_save(&mut doc);
    let out = Document::load_mem(&extract_browser_pdf_pages(&bytes, &[1]).unwrap().data).unwrap();
    assert_eq!(subset_group(&out).get(b"V").and_then(Object::as_name).unwrap(), b"A");

    let nested = doc.add_object(dictionary! {
        "Parent" => parent, "T" => Object::string_literal("nested"),
        "Kids" => vec![Object::Reference(live), Object::Reference(gone)],
    });
    for id in [live, gone] {
        doc.get_dictionary_mut(id).unwrap().set("Parent", nested);
    }
    doc.get_dictionary_mut(parent).unwrap().set("Kids", vec![Object::Reference(nested)]);
    let bytes = ws09_save(&mut doc);
    let out = Document::load_mem(&extract_browser_pdf_pages(&bytes, &[1]).unwrap().data).unwrap();
    assert_eq!(subset_group(&out).get(b"V").and_then(Object::as_name).unwrap(), b"A");
}
