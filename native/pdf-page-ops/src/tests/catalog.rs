#[test]
fn appends_page_labels_and_bookmarks_as_incremental_revision() {
    let (mut document, _page_id) = create_test_document();
    let input_path = temp_pdf_path("append-metadata-input");
    let output_path = temp_pdf_path("append-metadata-output");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&input_path, &original_bytes).unwrap();
    write(&output_path, &original_bytes).unwrap();

    append_native_mutations(
        &input_path,
        &output_path,
        &NativeMutationsFile {
            updates: Vec::new(),
            geometry_updates: Vec::new(),
            notes: Vec::new(),
            free_text_notes: Vec::new(),
            text_boxes: Vec::new(),
            deletes: Vec::new(),
            page_rotations: Vec::new(),
            ocr_correction: None,
            page_crops: Vec::new(),
            page_crop_removals: Vec::new(),
            page_labels: Some(PageLabelsMutation {
                total_pages: 1,
                ranges: vec![PageLabelRange {
                    start_page: 1,
                    style: Some("r".to_string()),
                    prefix: "intro-".to_string(),
                    start_number: 3,
                }],
            }),
            bookmarks: Some(BookmarksMutation {
                source: None,
                total_pages: 1,
                untitled_label: "Untitled".to_string(),
                items: vec![BookmarkEntry {
                    title: "Chapter 1".to_string(),
                    page_index: Some(0),
                    page_y_ratio: Some(0.5),
                    named_dest: None,
                    original_destination: None,
                    original_action: None,
                    original_named_dest: None,
                    bold: true,
                    italic: false,
                    color: Some("#336699".to_string()),
                    items: Vec::new(),
                }],
            }),
            opening_page: None,
            shapes: None,
            markup: None,
            placed_images: Vec::new(),
            placed_image_geometry_updates: Vec::new(),
            continuation: None,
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
    let page_labels = resolve_dictionary_object(
        &loaded,
        catalog(&loaded).get(b"PageLabels").unwrap(),
        "PageLabels",
    )
    .unwrap();
    let nums = page_labels.get(b"Nums").unwrap().as_array().unwrap();
    assert_eq!(nums.len(), 2);
    let range = nums[1].as_dict().unwrap();
    assert_eq!(range.get(b"S").unwrap().as_name().unwrap(), b"r");
    assert_eq!(
        pdf_string_to_text(range.get(b"P").unwrap()).unwrap(),
        "intro-"
    );
    assert_eq!(range.get(b"St").unwrap().as_i64().unwrap(), 3);

    let outlines_ref = catalog(&loaded)
        .get(b"Outlines")
        .unwrap()
        .as_reference()
        .unwrap();
    let outlines = loaded.get_dictionary(outlines_ref).unwrap();
    assert_eq!(outlines.get(b"Count").unwrap().as_i64().unwrap(), 1);
    let first_ref = outlines.get(b"First").unwrap().as_reference().unwrap();
    let first = loaded.get_dictionary(first_ref).unwrap();
    assert_eq!(
        pdf_string_to_text(first.get(b"Title").unwrap()).unwrap(),
        "Chapter 1"
    );
    assert!(first.get(b"Dest").is_ok());
    let dest = first.get(b"Dest").unwrap().as_array().unwrap();
    assert_eq!(dest.get(1).unwrap().as_name().unwrap(), b"XYZ");
    assert_eq!(dest.get(3).unwrap(), &Object::Integer(50));
    assert_eq!(first.get(b"F").unwrap().as_i64().unwrap(), 2);

    let _ = remove_file(input_path);
    let _ = remove_file(output_path);
}

#[test]
fn omitted_metadata_mutations_preserve_existing_catalog_metadata() {
    let (mut document, _page_id) = create_outline_fixture();
    let before = catalog(&document).clone();

    apply_native_mutations(
        &mut document,
        &NativeMutationsFile::default(),
        "D:20260609123456Z",
    )
    .unwrap();

    let after = catalog(&document);
    assert_eq!(
        after.get(b"PageLabels").unwrap(),
        before.get(b"PageLabels").unwrap()
    );
    assert_eq!(
        after.get(b"Outlines").unwrap(),
        before.get(b"Outlines").unwrap()
    );
}

#[test]
fn read_catalog_returns_outlines_and_page_labels() {
    let (document, _page_id) = create_outline_fixture();
    let catalog = read_pdf_document_catalog(&document);
    assert_eq!(catalog["pageLabels"].as_array().unwrap().len(), 1);
    assert_eq!(catalog["bookmarks"][0]["title"], "Parent");
    assert_eq!(catalog["bookmarks"][0]["pageIndex"], 0);
}

#[test]
fn add_implicit_default_page_label_range_only_when_source_needs_a_reset() {
    let mut sparse = vec![PdfCombinePageLabelRange {
        page_index: 2,
        style: Some("r".to_string()),
        prefix: None,
        start: None,
    }];
    add_implicit_default_page_label_range(&mut sparse, 3);
    assert_eq!(sparse[0].page_index, 0);
    assert_eq!(sparse[1].page_index, 2);

    let mut explicit = vec![PdfCombinePageLabelRange {
        page_index: 0,
        style: Some("r".to_string()),
        prefix: None,
        start: None,
    }];
    add_implicit_default_page_label_range(&mut explicit, 3);
    assert_eq!(explicit.len(), 1);

    let mut empty = Vec::new();
    add_implicit_default_page_label_range(&mut empty, 0);
    assert!(empty.is_empty());
}

#[test]
fn read_catalog_terminates_on_cyclic_outline() {
    let mut document = create_test_document().0;
    let item_id = document.new_object_id();
    document.set_object(
        item_id,
        Object::Dictionary(dictionary! {
            "Title" => Object::string_literal("Loop"),
            "Next" => Object::Reference(item_id),
        }),
    );
    let outlines_id = document.new_object_id();
    document.set_object(
        outlines_id,
        Object::Dictionary(dictionary! {"First" => Object::Reference(item_id)}),
    );
    let root_id = document
        .trailer
        .get(b"Root")
        .unwrap()
        .as_reference()
        .unwrap();
    document
        .get_dictionary_mut(root_id)
        .unwrap()
        .set("Outlines", Object::Reference(outlines_id));

    let bookmarks = read_pdf_outline(&document, false).unwrap();
    assert_eq!(bookmarks.len(), 1);
    assert!(bookmarks[0].items.is_empty());
}

#[test]
fn read_catalog_resolves_named_destinations_through_the_name_tree() {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_ids = (0..3)
        .map(|_| document.add_object(dictionary! {"Type" => "Page", "Parent" => pages_id}))
        .collect::<Vec<_>>();
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => 3,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        },
    );
    let fit = |page_id: ObjectId| {
        Object::Array(vec![
            Object::Reference(page_id),
            Object::Name(b"Fit".to_vec()),
        ])
    };
    let root_id = document.new_object_id();
    let first_leaf_id = document.add_object(dictionary! {
        "Limits" => vec![Object::string_literal("dup"), Object::string_literal("shared")],
        "Names" => vec![
            Object::string_literal("dup"), fit(page_ids[0]),
            Object::string_literal("legacy"), fit(page_ids[0]),
            Object::string_literal("shared"), fit(page_ids[1]),
        ],
    });
    let second_leaf_id = document.add_object(dictionary! {
        "Limits" => vec![Object::string_literal("dup"), Object::string_literal("wrapped")],
        "Names" => vec![
            Object::string_literal("dup"), fit(page_ids[2]),
            Object::string_literal("wrapped"),
            Object::Dictionary(dictionary! {"D" => fit(page_ids[2])}),
        ],
    });
    // The root lists itself as a kid; the walk must stop rather than loop.
    document.set_object(
        root_id,
        dictionary! {
            "Kids" => vec![
                Object::Reference(first_leaf_id),
                Object::Reference(second_leaf_id),
                Object::Reference(root_id),
            ],
        },
    );
    let outline_titles = ["dup", "legacy", "shared", "wrapped", "missing", "shared"];
    let outlines_id = document.new_object_id();
    let item_ids = outline_titles
        .iter()
        .map(|_| document.new_object_id())
        .collect::<Vec<_>>();
    for (index, (item_id, name)) in item_ids.iter().zip(outline_titles).enumerate() {
        let mut item = dictionary! {
            "Title" => Object::string_literal(name),
            "Parent" => outlines_id,
            "Dest" => Object::string_literal(name),
        };
        if let Some(next_id) = item_ids.get(index + 1) {
            item.set("Next", Object::Reference(*next_id));
        }
        document.set_object(*item_id, item);
    }
    document.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => Object::Reference(item_ids[0]),
            "Last" => Object::Reference(*item_ids.last().unwrap()),
            "Count" => i64::try_from(item_ids.len()).unwrap(),
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => outlines_id,
        "Dests" => dictionary! {"legacy" => fit(page_ids[1])},
        "Names" => dictionary! {"Dests" => root_id},
    });
    document.trailer.set("Root", catalog_id);

    let bookmarks = read_pdf_outline(&document, false).unwrap();
    let resolved = bookmarks
        .iter()
        .map(|bookmark| (bookmark.title.as_str(), bookmark.page_index))
        .collect::<Vec<_>>();
    assert_eq!(
        resolved,
        [
            ("dup", Some(0)),
            ("legacy", Some(1)),
            ("shared", Some(1)),
            ("wrapped", Some(2)),
            ("missing", None),
            ("shared", Some(1)),
        ]
    );
}

#[test]
fn a_renamed_bookmark_with_a_twice_defined_name_opens_the_same_page() {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_ids = (0..2)
        .map(|_| document.add_object(dictionary! {"Type" => "Page", "Parent" => pages_id}))
        .collect::<Vec<_>>();
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => 2,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        },
    );
    let fit = |page_id| {
        Object::Array(vec![
            Object::Reference(page_id),
            Object::Name(b"Fit".to_vec()),
        ])
    };
    let outlines_id = document.new_object_id();
    let item_id = document.add_object(dictionary! {
        "Title" => Object::string_literal("Old"),
        "Parent" => outlines_id,
        "Dest" => Object::Name(b"Dual".to_vec()),
    });
    document.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => item_id,
            "Last" => item_id,
            "Count" => 1,
        },
    );
    // `/Dual` (a name) opens page 1; `(Dual)` (a string) opens page 2.
    let tree_id = document.add_object(dictionary! {
        "Names" => vec![Object::string_literal("Dual"), fit(page_ids[1])],
    });
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => outlines_id,
        "Dests" => dictionary! {"Dual" => fit(page_ids[0])},
        "Names" => dictionary! {"Dests" => tree_id},
    });
    document.trailer.set("Root", catalog_id);

    let mut items = read_pdf_outline(&document, true).unwrap();
    assert_eq!(items[0].page_index, Some(0));
    items[0].title = "Renamed".to_string();
    let mutation = BookmarksMutation {
        source: None,
        total_pages: 2,
        untitled_label: "Untitled".to_string(),
        items,
    };
    set_bookmarks(&mut document, &mutation, None).unwrap();

    let saved = read_pdf_outline(&document, true).unwrap();
    assert_eq!(saved[0].title, "Renamed");
    assert_eq!(saved[0].page_index, Some(0));
}

#[test]
fn saves_and_reopens_10_001_bookmarks_across_path_addressed_fragments() {
    let (mut document, _page_id) = create_test_document();
    let input_path = temp_pdf_path("append-bookmark-subtree-input");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();

    let entry = |title: String| BookmarkEntry {
        title,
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
    };
    let save = |incremental: bool, items: Vec<BookmarkEntry>, chunk_index: Option<u32>| {
        let mutations = NativeMutationsFile {
            bookmarks: Some(BookmarksMutation {
                source: None,
                total_pages: 1,
                untitled_label: "Untitled".to_string(),
                items,
            }),
            continuation: chunk_index.map(|chunk_index| NativeMutationContinuation {
                family: NativeMutationContinuationFamily::Bookmarks,
                chunk_index,
                chunk_count: 3,
                bookmark_path: vec![0],
            }),
            ..NativeMutationsFile::default()
        };
        let modified_at = "D:20260609123456+03'00'";
        if incremental {
            append_native_mutations(&input_path, &input_path, &mutations, modified_at)
        } else {
            write_native_mutations_path(
                &input_path,
                &input_path,
                &mutations,
                modified_at,
                None,
            )
        }
        .unwrap();
    };
    let children = (0..10_000)
        .map(|index| entry(format!("Child {index}")))
        .collect::<Vec<_>>();

    // The incremental append and the full rewrite read back the same outline.
    for incremental in [true, false] {
        write(&input_path, &original_bytes).unwrap();
        save(incremental, vec![entry("Root".to_string())], None);
        for (chunk_index, chunk) in children.chunks(5_000).enumerate() {
            let chunk_index = u32::try_from(chunk_index + 1).unwrap();
            save(incremental, chunk.to_vec(), Some(chunk_index));
        }

        let loaded = Document::load(&input_path).unwrap();
        let outlines_ref = catalog(&loaded)
            .get(b"Outlines")
            .unwrap()
            .as_reference()
            .unwrap();
        let outlines = loaded.get_dictionary(outlines_ref).unwrap();
        assert_eq!(outlines.get(b"Count").unwrap().as_i64().unwrap(), 10_001);
        let root_ref = outlines.get(b"First").unwrap().as_reference().unwrap();
        let root = loaded.get_dictionary(root_ref).unwrap();
        assert_eq!(root.get(b"Count").unwrap().as_i64().unwrap(), 10_000);
        let mut child_ref = root.get(b"First").unwrap().as_reference().unwrap();
        for expected_index in 0..10_000 {
            let child = loaded.get_dictionary(child_ref).unwrap();
            assert_eq!(
                pdf_string_to_text(child.get(b"Title").unwrap()).unwrap(),
                format!("Child {expected_index}"),
                "incremental: {incremental}",
            );
            if expected_index < 9_999 {
                child_ref = child.get(b"Next").unwrap().as_reference().unwrap();
            } else {
                assert!(child.get(b"Next").is_err());
            }
        }
    }

    let _ = remove_file(input_path);
}

#[test]
fn continues_page_labels_after_a_first_page_with_its_own_start_number() {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_ids = (0..3)
        .map(|_| document.add_object(dictionary! {"Type" => "Page", "Parent" => pages_id}))
        .collect::<Vec<_>>();
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => 3,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        },
    );
    let catalog_id = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
    document.trailer.set("Root", catalog_id);
    let input_path = temp_pdf_path("continue-page-labels-input");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();

    let range = |start_page, style: &str, start_number| PageLabelRange {
        start_page,
        style: Some(style.to_string()),
        prefix: String::new(),
        start_number,
    };
    // The page-label limit splits a long label list; only the first fragment
    // names page 1, here with a start number of its own.
    let fragments = [
        (vec![range(1, "D", 5), range(2, "D", 10)], None),
        (
            vec![range(3, "r", 1)],
            Some(NativeMutationContinuation {
                family: NativeMutationContinuationFamily::PageLabels,
                chunk_index: 1,
                chunk_count: 2,
                bookmark_path: Vec::new(),
            }),
        ),
    ];
    // The incremental append and the full rewrite read back the same labels.
    for incremental in [true, false] {
        write(&input_path, &original_bytes).unwrap();
        for (ranges, continuation) in fragments.clone() {
            let mutations = NativeMutationsFile {
                updates: Vec::new(),
                geometry_updates: Vec::new(),
                notes: Vec::new(),
                free_text_notes: Vec::new(),
                text_boxes: Vec::new(),
                deletes: Vec::new(),
                page_rotations: Vec::new(),
                ocr_correction: None,
            page_crops: Vec::new(),
                page_crop_removals: Vec::new(),
                page_labels: Some(PageLabelsMutation {
                    total_pages: 3,
                    ranges,
                }),
                bookmarks: None,
                opening_page: None,
                shapes: None,
                markup: None,
                placed_images: Vec::new(),
                placed_image_geometry_updates: Vec::new(),
                continuation,
            };
            let modified_at = "D:20260609123456+03'00'";
            if incremental {
                append_native_mutations(&input_path, &input_path, &mutations, modified_at)
            } else {
                write_native_mutations_path(
                    &input_path,
                    &input_path,
                    &mutations,
                    modified_at,
                    None,
                )
            }
            .unwrap();
        }

        let loaded = Document::load(&input_path).unwrap();
        let page_count = u32::try_from(loaded.get_pages().len()).unwrap();
        let labels = read_page_label_ranges(
            &loaded,
            loaded.catalog().unwrap().get(b"PageLabels").unwrap(),
            page_count,
        )
        .unwrap();
        assert_eq!(
            labels
                .iter()
                .map(|label| (label.page_index, label.style.as_deref(), label.start))
                .collect::<Vec<_>>(),
            vec![
                (0, Some("D"), Some(5)),
                (1, Some("D"), Some(10)),
                (2, Some("r"), None),
            ],
            "incremental: {incremental}",
        );
    }

    let _ = remove_file(input_path);
}

#[test]
fn appends_metadata_removal_as_incremental_revision() {
    let (mut document, _page_id) = create_test_document();
    set_page_labels(
        &mut document,
        &PageLabelsMutation {
            total_pages: 1,
            ranges: vec![PageLabelRange {
                start_page: 1,
                style: Some("A".to_string()),
                prefix: "old-".to_string(),
                start_number: 2,
            }],
        },
        false,
    )
    .unwrap();
    set_bookmarks(
        &mut document,
        &BookmarksMutation {
            source: None,
            total_pages: 1,
            untitled_label: "Untitled".to_string(),
            items: vec![BookmarkEntry {
                title: "Old".to_string(),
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

    let pdf_path = temp_pdf_path("append-metadata-removal");
    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();
    write(&pdf_path, &original_bytes).unwrap();

    append_native_mutations(
        &pdf_path,
        &pdf_path,
        &NativeMutationsFile {
            updates: Vec::new(),
            geometry_updates: Vec::new(),
            notes: Vec::new(),
            free_text_notes: Vec::new(),
            text_boxes: Vec::new(),
            deletes: Vec::new(),
            page_rotations: Vec::new(),
            ocr_correction: None,
            page_crops: Vec::new(),
            page_crop_removals: Vec::new(),
            page_labels: Some(PageLabelsMutation {
                total_pages: 1,
                ranges: vec![PageLabelRange {
                    start_page: 1,
                    style: Some("D".to_string()),
                    prefix: String::new(),
                    start_number: 1,
                }],
            }),
            bookmarks: Some(BookmarksMutation {
                source: None,
                total_pages: 1,
                untitled_label: "Untitled".to_string(),
                items: Vec::new(),
            }),
            opening_page: None,
            shapes: None,
            markup: None,
            placed_images: Vec::new(),
            placed_image_geometry_updates: Vec::new(),
            continuation: None,
        },
        "D:20260609123456+03'00'",
    )
    .unwrap();

    let loaded = Document::load(&pdf_path).unwrap();
    let catalog = catalog(&loaded);
    assert!(catalog.get(b"PageLabels").is_err());
    assert!(catalog.get(b"Outlines").is_err());

    let _ = remove_file(pdf_path);
}

struct NoDensePageIds<'a>(&'a Document);

impl PdfObjectSource for NoDensePageIds<'_> {
    fn stored_object(&self, object_id: ObjectId) -> Option<&Object> {
        self.0.objects.get(&object_id)
    }

    fn page_ids(&self) -> BTreeMap<u32, ObjectId> {
        panic!("the bounded page resolver must not request a dense page map")
    }

    fn root_id(&self) -> Result<ObjectId> {
        Ok(self.0.trailer.get(b"Root")?.as_reference()?)
    }
}

struct CountingPageTreeNodes<'a> {
    document: &'a Document,
    page_tree_node_reads: &'a std::sync::atomic::AtomicUsize,
}

impl PdfObjectSource for CountingPageTreeNodes<'_> {
    fn stored_object(&self, object_id: ObjectId) -> Option<&Object> {
        let object = self.document.objects.get(&object_id)?;
        let is_page_tree_node = object
            .as_dict()
            .ok()
            .and_then(|dictionary| dictionary.get(b"Type").ok())
            .and_then(|object| object.as_name().ok())
            .is_some_and(|name| name == b"Page" || name == b"Pages");
        if is_page_tree_node {
            self.page_tree_node_reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Some(object)
    }

    fn page_ids(&self) -> BTreeMap<u32, ObjectId> {
        panic!("the bounded page resolver must not request a dense page map")
    }

    fn root_id(&self) -> Result<ObjectId> {
        Ok(self.document.trailer.get(b"Root")?.as_reference()?)
    }
}

fn flatten_million_page_tree(document: &mut Document, first_page_id: ObjectId) {
    const PAGE_COUNT: usize = 1_000_000;
    let catalog_id = document.root_id().unwrap();
    let root_pages_id = document
        .get_dictionary(catalog_id)
        .unwrap()
        .get(b"Pages")
        .unwrap()
        .as_reference()
        .unwrap();
    let first_group_id = document
        .get_dictionary(root_pages_id)
        .unwrap()
        .get(b"Kids")
        .unwrap()
        .as_array()
        .unwrap()[0]
        .as_reference()
        .unwrap();

    document
        .get_dictionary_mut(root_pages_id)
        .unwrap()
        .set("Kids", vec![Object::Reference(first_group_id)]);
    document
        .get_dictionary_mut(first_group_id)
        .unwrap()
        .set("Count", Object::Integer(PAGE_COUNT as i64));
    document.get_dictionary_mut(first_group_id).unwrap().set(
        "Kids",
        Object::Array(vec![Object::Reference(first_page_id); PAGE_COUNT]),
    );
}

fn create_sparse_million_page_document() -> (Document, ObjectId, ObjectId) {
    // Keep only the two leaves that the test resolves. The large /Count
    // values model the untouched branches retained by a structural path
    // loader, where constructing a dense page map would defeat the load.
    const PAGE_COUNT: i64 = 1_000_000;
    let mut document = Document::with_version("1.7");
    let root_pages_id = document.new_object_id();
    let first_group_id = document.new_object_id();
    let last_group_id = document.new_object_id();
    let first_page_id = document.new_object_id();
    let last_page_id = document.new_object_id();

    for (page_id, parent_id) in [
        (first_page_id, first_group_id),
        (last_page_id, last_group_id),
    ] {
        document.set_object(
            page_id,
            dictionary! {
                "Type" => "Page",
                "Parent" => parent_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            },
        );
    }
    document.set_object(
        first_group_id,
        dictionary! {
            "Type" => "Pages",
            "Parent" => root_pages_id,
            "Kids" => vec![Object::Reference(first_page_id)],
            "Count" => PAGE_COUNT - 1,
        },
    );
    document.set_object(
        last_group_id,
        dictionary! {
            "Type" => "Pages",
            "Parent" => root_pages_id,
            "Kids" => vec![Object::Reference(last_page_id)],
            "Count" => 1,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => root_pages_id,
    });
    document.set_object(
        root_pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![
                Object::Reference(first_group_id),
                Object::Reference(last_group_id),
            ],
            "Count" => PAGE_COUNT,
        },
    );
    document.trailer.set("Root", catalog_id);
    (document, first_page_id, last_page_id)
}

fn create_overlay_source_document() -> Document {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let font_id = document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let page_ids = (0..2)
        .map(|_| {
            let content_id = document.add_object(Stream::new(
                Dictionary::new(),
                b"BT /F1 12 Tf 10 20 Td (OCR) Tj ET".to_vec(),
            ));
            document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "F1" => font_id },
                },
                "Contents" => content_id,
            })
        })
        .collect::<Vec<_>>();
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.into_iter().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => 2,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    document
}

fn create_aliasing_overlay_target() -> (Document, ObjectId) {
    let (mut document, page_id) = create_test_document();
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Resources", Dictionary::new());
    let pages_id = document
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Parent")
        .unwrap()
        .as_reference()
        .unwrap();
    let pages = document.get_dictionary_mut(pages_id).unwrap();
    pages.set(
        "Kids",
        vec![Object::Reference(page_id), Object::Reference(page_id)],
    );
    pages.set("Count", 2);
    (document, page_id)
}

fn create_flat_million_page_overlay_target() -> Document {
    let (mut document, first_page_id, _) = create_sparse_million_page_document();
    document
        .get_dictionary_mut(first_page_id)
        .unwrap()
        .set("Resources", Dictionary::new());
    flatten_million_page_tree(&mut document, first_page_id);
    document
}

#[test]
fn resolves_million_page_tree_counts_without_collecting_page_ids() {
    let (document, first_page_id, last_page_id) = create_sparse_million_page_document();
    let source = NoDensePageIds(&document);
    let resolver = PageTreeResolver::new(&source).unwrap();

    assert_eq!(resolver.page_count(), 1_000_000);
    assert_eq!(resolver.page_id(&source, 1).unwrap(), first_page_id);
    assert_eq!(resolver.page_id(&source, 1_000_000).unwrap(), last_page_id);
    assert!(resolver.page_id(&source, 1_000_001).is_err());
}

#[test]
fn visits_pages_without_retaining_a_dense_page_map() {
    let (document, page_id) = create_test_document();
    let source = NoDensePageIds(&document);
    let resolver = PageTreeResolver::new(&source).unwrap();
    let mut visited = Vec::new();

    resolver
        .for_each_page_id(&source, |visited_page_id| {
            visited.push(visited_page_id);
            Ok(())
        })
        .unwrap();

    assert_eq!(visited, vec![page_id]);
}

#[test]
fn applies_labels_and_bookmarks_to_sparse_million_page_tree() {
    let (mut document, first_page_id, last_page_id) = create_sparse_million_page_document();
    let page_labels = PageLabelsMutation {
        total_pages: 1_000_000,
        ranges: vec![
            PageLabelRange {
                start_page: 1,
                style: Some("D".to_string()),
                prefix: "front-".to_string(),
                start_number: 1,
            },
            PageLabelRange {
                start_page: 1_000_000,
                style: Some("r".to_string()),
                prefix: "back-".to_string(),
                start_number: 7,
            },
        ],
    };
    set_page_labels(&mut document, &page_labels, false).unwrap();

    let bookmarks = BookmarksMutation {
        source: None,
        total_pages: 1_000_000,
        untitled_label: "Untitled".to_string(),
        items: vec![
            BookmarkEntry {
                title: "First".to_string(),
                page_index: Some(0),
                page_y_ratio: Some(0.25),
                named_dest: None,
                    original_destination: None,
                    original_action: None,
                    original_named_dest: None,
                bold: false,
                italic: false,
                color: None,
                items: Vec::new(),
            },
            BookmarkEntry {
                title: "Last".to_string(),
                page_index: Some(999_999),
                page_y_ratio: Some(0.75),
                named_dest: None,
                    original_destination: None,
                    original_action: None,
                    original_named_dest: None,
                bold: true,
                italic: true,
                color: Some("#336699".to_string()),
                items: Vec::new(),
            },
        ],
    };
    set_bookmarks(&mut document, &bookmarks, None).unwrap();

    validate_page_labels_document_postconditions(&document, &page_labels).unwrap();
    validate_bookmarks_document_postconditions(&document, &bookmarks, None).unwrap();

    let outlines_id = catalog(&document)
        .get(b"Outlines")
        .unwrap()
        .as_reference()
        .unwrap();
    let first = document
        .get_dictionary(
            document
                .get_dictionary(outlines_id)
                .unwrap()
                .get(b"First")
                .unwrap()
                .as_reference()
                .unwrap(),
        )
        .unwrap();
    let last = document
        .get_dictionary(first.get(b"Next").unwrap().as_reference().unwrap())
        .unwrap();
    assert_eq!(
        first.get(b"Dest").unwrap().as_array().unwrap()[0],
        Object::Reference(first_page_id)
    );
    assert_eq!(
        last.get(b"Dest").unwrap().as_array().unwrap()[0],
        Object::Reference(last_page_id)
    );
}

#[test]
fn validates_sparse_shape_and_annotation_postconditions_without_a_full_page_walk() {
    let (mut document, first_page_id, _) = create_sparse_million_page_document();
    let shape = rectangle_shape("evb-shape:bounded", "#336699");
    let shape_mutation = ShapesMutation {
        total_pages: 1_000_000,
        rewrite_shape_state: true,
        shapes: vec![shape],
        deleted_annotation_ids: Vec::new(),
        deleted_stable_keys: Vec::new(),
    };
    apply_shape_annotations(
        &mut document,
        &shape_mutation,
        "D:20260609123456Z",
        &mut None,
    )
    .unwrap();

    let note_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
    });
    let mut annots = get_page_annots(&document, first_page_id).unwrap();
    annots.push(Object::Reference(note_id));
    document
        .get_dictionary_mut(first_page_id)
        .unwrap()
        .set("Annots", Object::Array(annots));

    flatten_million_page_tree(&mut document, first_page_id);

    reset_page_tree_node_read_count();
    apply_shape_annotations(
        &mut document,
        &shape_mutation,
        "D:20260609123456Z",
        &mut None,
    )
    .unwrap();
    assert!(
        page_tree_node_read_count() < 100,
        "shape mutation walked too many page-tree nodes: {}",
        page_tree_node_read_count()
    );

    let delete = AnnotationDelete {
        page_index: 0,
        object_number: Some(note_id.0),
        generation_number: Some(note_id.1),
        stable_key: None,
        created_at: None,
    };
    reset_page_tree_node_read_count();
    delete_annotations(&mut document, std::slice::from_ref(&delete)).unwrap();
    assert!(
        page_tree_node_read_count() < 100,
        "annotation mutation walked too many page-tree nodes: {}",
        page_tree_node_read_count()
    );

    let page_tree_node_reads = std::sync::atomic::AtomicUsize::new(0);
    let source = CountingPageTreeNodes {
        document: &document,
        page_tree_node_reads: &page_tree_node_reads,
    };
    validate_shapes_document_postconditions(&source, &shape_mutation).unwrap();
    validate_annotation_delete_document_postconditions(&source, &[delete]).unwrap();

    assert!(
        page_tree_node_reads.load(std::sync::atomic::Ordering::Relaxed) < 100,
        "bounded postconditions walked too many page-tree nodes: {}",
        page_tree_node_reads.load(std::sync::atomic::Ordering::Relaxed)
    );
}

#[test]
fn applies_sparse_shape_and_annotation_mutations_incrementally_without_a_full_page_walk() {
    let (mut document, first_page_id, _) = create_sparse_million_page_document();
    let note_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
    });
    document
        .get_dictionary_mut(first_page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(note_id)]);
    flatten_million_page_tree(&mut document, first_page_id);

    let mut incremental = IncrementalDocument::from_document(document, 0, None);
    let shape = rectangle_shape("evb-shape:incremental-bounded", "#336699");
    let shape_mutation = ShapesMutation {
        total_pages: 1_000_000,
        rewrite_shape_state: true,
        shapes: vec![shape],
        deleted_annotation_ids: Vec::new(),
        deleted_stable_keys: Vec::new(),
    };

    reset_page_tree_node_read_count();
    apply_shape_annotations(
        &mut incremental,
        &shape_mutation,
        "D:20260609123456Z",
        &mut None,
    )
    .unwrap();
    assert!(
        page_tree_node_read_count() < 100,
        "incremental shape mutation walked too many page-tree nodes: {}",
        page_tree_node_read_count()
    );

    let delete = AnnotationDelete {
        page_index: 0,
        object_number: Some(note_id.0),
        generation_number: Some(note_id.1),
        stable_key: None,
        created_at: None,
    };
    reset_page_tree_node_read_count();
    delete_annotations(&mut incremental, std::slice::from_ref(&delete)).unwrap();
    assert!(
        page_tree_node_read_count() < 100,
        "incremental annotation mutation walked too many page-tree nodes: {}",
        page_tree_node_read_count()
    );

    let revision = &incremental;
    let annots = get_page_annots(revision, first_page_id).unwrap();
    assert_eq!(annots.len(), 1);
    let shape_id = annots[0].as_reference().unwrap();
    assert_eq!(
        read_managed_shape_stable_key(revision.dictionary(shape_id).unwrap()).as_deref(),
        Some("evb-shape:incremental-bounded")
    );
}

#[test]
fn overlays_high_index_pages_in_million_page_batches_without_a_full_page_walk() {
    let source = create_overlay_source_document();
    for (source_page_index, output_page_index) in [(0, 999_998), (1, 999_999)] {
        let target = create_flat_million_page_overlay_target();
        let mut incremental = IncrementalDocument::from_document(target, 0, None);
        let instructions = TextLayerFile {
            provenance_stamp_hex: None,
            pages: vec![TextLayerInstruction {
                source_page_index,
                output_page_index,
                matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                filter_to_output_page: false,
                normalize_greek_micro_sign: false,
                link_only: false,
                unmapped_geometry: false,
                source_region: None,
            }],
        };

        reset_page_tree_node_read_count();
        overlay_text_layers_incremental(&mut incremental, &source, &instructions).unwrap();
        assert!(
            page_tree_node_read_count() < 100,
            "overlay-text batch resolved too many page-tree nodes: {}",
            page_tree_node_read_count()
        );

        let target_page_id = PageTreeResolver::new(&incremental.previous_document)
            .unwrap()
            .page_id(
                &incremental.previous_document,
                u32::try_from(output_page_index.checked_add(1).unwrap()).unwrap(),
            )
            .unwrap();
        assert!(!incremental
            .new_document
            .get_page_contents(target_page_id)
            .is_empty());
    }
}

#[test]
fn scan_split_margin_does_not_expose_the_other_leafs_text() {
    let source = create_overlay_source_document();
    // The source word starts at x=10. Both matched canvases are wide
    // enough to display it, but only the left leaf owns it.
    for (x, expected) in [(0, "OCR"), (100, "")] {
        let (target, page_id) = create_aliasing_overlay_target();
        let mut incremental = IncrementalDocument::from_document(target, 0, None);
        let instructions: TextLayerFile = serde_json::from_value(serde_json::json!({
            "pages": [{
                "sourcePageIndex": 0, "outputPageIndex": 0,
                "matrix": [1,0,0,1,0,0], "filterToOutputPage": true,
                "sourceRegion": {"matrix":[1,0,0,1,0,0],"rect":{"x":x,"y":0,"width":100,"height":100}}
            }]
        })).unwrap();
        overlay_text_layers_incremental(&mut incremental, &source, &instructions).unwrap();
        // A clipped word can leave positioning operators and an empty text object.
        let content = incremental.new_document.get_page_content(page_id);
        let operations = lopdf::content::Content::decode_strict(&content).unwrap().operations;
        let mut shown = Vec::new();
        for operation in operations {
            if matches!(operation.operator.as_str(), "TJ" | "Tj") {
                for operand in &operation.operands {
                    let values = operand.as_array().map(Vec::as_slice)
                        .unwrap_or_else(|_| std::slice::from_ref(operand));
                    for value in values {
                        if let Ok(text) = value.as_str() {
                            shown.extend_from_slice(text);
                        }
                    }
                }
            }
        }
        assert_eq!(shown, expected.as_bytes());
    }
}

#[test]
fn overlays_multiple_instructions_for_one_target_page_without_resetting_contents() {
    let source = create_overlay_source_document();
    let (target, target_page_id) = create_aliasing_overlay_target();
    let mut incremental = IncrementalDocument::from_document(target, 0, None);
    let instructions = TextLayerFile {
        provenance_stamp_hex: None,
        pages: vec![
            TextLayerInstruction {
                source_page_index: 0,
                output_page_index: 0,
                matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                filter_to_output_page: false,
                normalize_greek_micro_sign: false,
                link_only: false,
                unmapped_geometry: false,
                source_region: None,
            },
            TextLayerInstruction {
                source_page_index: 1,
                output_page_index: 1,
                matrix: [1.0, 0.0, 0.0, 1.0, 20.0, 0.0],
                filter_to_output_page: false,
                normalize_greek_micro_sign: false,
                link_only: false,
                unmapped_geometry: false,
                source_region: None,
            },
        ],
    };

    overlay_text_layers_incremental(&mut incremental, &source, &instructions).unwrap();

    assert_eq!(
        incremental
            .new_document
            .get_page_contents(target_page_id)
            .len(),
        2
    );
}

#[test]
fn overlays_source_batches_for_one_target_page_without_resetting_prior_batch() {
    let source = create_overlay_source_document();
    let (target, target_page_id) = create_aliasing_overlay_target();
    let mut incremental = IncrementalDocument::from_document(target, 0, None);
    let instruction = |source_page_index, output_page_index| TextLayerFile {
        provenance_stamp_hex: None,
        pages: vec![TextLayerInstruction {
            source_page_index,
            output_page_index,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            filter_to_output_page: false,
            normalize_greek_micro_sign: false,
            link_only: false,
            unmapped_geometry: false,
            source_region: None,
        }],
    };

    overlay_text_layers_incremental(&mut incremental, &source, &instruction(0, 0)).unwrap();
    overlay_text_layers_incremental(&mut incremental, &source, &instruction(1, 1)).unwrap();

    assert_eq!(
        incremental
            .new_document
            .get_page_contents(target_page_id)
            .len(),
        2
    );
}

// Inspect the same final publication phase as the path writer, after both
// eager and incremental copy stages have assigned their output identities.
fn finalize_cleanup_copy(target: &mut Document, source: &Document, instructions: &TextLayerFile) {
    let source_path = temp_pdf_path("cleanup-final-source");
    let output_path = temp_pdf_path("cleanup-final-output");
    source.clone().save(&source_path).unwrap();
    target.save(&output_path).unwrap();
    rebind_retained_destinations(&output_path, &source_path, instructions).unwrap();
    *target = Document::load(&output_path).unwrap();
    remove_file(source_path).unwrap();
    remove_file(output_path).unwrap();
}

#[cfg(unix)]
#[test]
fn final_overlay_never_reads_a_source_attachment_assembly_drops() {
    use std::io::{Seek, SeekFrom, Write};
    const ATTACHMENT_BYTES: u64 = MAX_ENCODED_PDF_BYTES as u64 + 1;
    let source_path = temp_pdf_path("cleanup-final-attachment-source");
    let output_path = temp_pdf_path("cleanup-final-attachment-output");
    let mut source = create_overlay_source_document();
    let attachment = source.add_object(Stream::new(Dictionary::new(), b"x".to_vec()));
    let filespec = source.add_object(dictionary! {
        "Type" => "Filespec", "F" => Object::string_literal("scan.bin"),
        "EF" => dictionary! { "F" => attachment },
    });
    source.catalog_mut().unwrap().set(
        "Names",
        dictionary! {
            "EmbeddedFiles" => dictionary! {
                "Names" => vec![Object::string_literal("scan.bin"), filespec.into()],
            },
        },
    );
    source.save(&source_path).unwrap();
    // A revision makes the attachment 512 MiB and a byte, over a sparse hole.
    let len = fs::metadata(&source_path).unwrap().len();
    let (prev, _) = crate::read_terminal_xref(&source_path, len).unwrap();
    let root = source.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let mut file = fs::OpenOptions::new().write(true).open(&source_path).unwrap();
    file.seek(SeekFrom::End(0)).unwrap();
    write!(
        file,
        "{} 0 obj\n<< /Type /EmbeddedFile /Length {ATTACHMENT_BYTES} >>\nstream\n",
        attachment.0
    )
    .unwrap();
    file.seek(SeekFrom::Current(ATTACHMENT_BYTES as i64)).unwrap();
    file.write_all(b"\nendstream\nendobj\n").unwrap();
    let xref = file.stream_position().unwrap();
    write!(
        file,
        "xref\n{} 1\n{len:010} 00000 n \ntrailer\n<< /Size {} /Root {} 0 R /Prev {prev} >>\nstartxref\n{xref}\n%%EOF\n",
        attachment.0,
        source.max_id + 1,
        root.0
    )
    .unwrap();
    drop(file);
    assert!(fs::metadata(&source_path).unwrap().len() > ATTACHMENT_BYTES);
    let mut target = create_overlay_source_document();
    target.save(&output_path).unwrap();
    let instructions = TextLayerFile {
        provenance_stamp_hex: None,
        pages: vec![TextLayerInstruction {
            source_page_index: 0,
            output_page_index: 0,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            filter_to_output_page: false,
            normalize_greek_micro_sign: false,
            link_only: true,
            unmapped_geometry: false,
            source_region: None,
        }],
    };

    rebind_retained_destinations(&output_path, &source_path, &instructions).unwrap();
    let output = Document::load(&output_path).unwrap();
    let catalog = output.catalog().unwrap();
    let names = catalog.get(b"Names").and_then(|names| output.dereference(names));
    assert!(names.is_ok_and(|(_, names)| !names.as_dict().unwrap().has(b"EmbeddedFiles")));
    assert_eq!(output.get_pages().len(), 2);
    remove_file(source_path).unwrap();
    remove_file(output_path).unwrap();
}

#[test]
fn final_overlay_records_the_run_provenance_stamp_and_keeps_other_info() {
    let source = create_overlay_source_document();
    let mut target = create_overlay_source_document();
    let info = target.add_object(dictionary! {
        "Title" => Object::string_literal("Merged batches"),
        "EVBScanCleanup" => Object::string_literal("6261746368"),
    });
    target.trailer.set("Info", info);
    let instructions = TextLayerFile {
        provenance_stamp_hex: Some("72756e".to_owned()),
        pages: vec![TextLayerInstruction {
            source_page_index: 0,
            output_page_index: 0,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            filter_to_output_page: false,
            normalize_greek_micro_sign: false,
            link_only: true,
            unmapped_geometry: false,
            source_region: None,
        }],
    };
    finalize_cleanup_copy(&mut target, &source, &instructions);
    let info = target
        .dereference(target.trailer.get(b"Info").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert_eq!(
        info.get(b"EVBScanCleanup").unwrap().as_str().unwrap(),
        b"72756e",
        "the run's stamp replaces the batch stamp"
    );
    assert_eq!(info.get(b"Title").unwrap().as_str().unwrap(), b"Merged batches");
}

#[test]
fn final_overlay_preserves_source_title_and_author_without_copying_other_info() {
    let mut source = create_overlay_source_document();
    let source_info = source.add_object(dictionary! {
        "Title" => Object::string_literal("Atlas of bounded test fixtures"),
        "Author" => Object::string_literal("Paper Author"),
        "Creator" => Object::string_literal("Source Creator"),
        "ModDate" => Object::string_literal("D:20260101000000Z"),
    });
    source.trailer.set("Info", source_info);

    let mut target = create_overlay_source_document();
    let instructions = TextLayerFile {
        provenance_stamp_hex: Some("72756e".to_owned()),
        pages: vec![TextLayerInstruction {
            source_page_index: 0,
            output_page_index: 0,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            filter_to_output_page: false,
            normalize_greek_micro_sign: false,
            link_only: true,
            unmapped_geometry: false,
            source_region: None,
        }],
    };
    finalize_cleanup_copy(&mut target, &source, &instructions);

    let info = target
        .dereference(target.trailer.get(b"Info").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert_eq!(
        pdf_string_to_text(info.get(b"Title").unwrap()).as_deref(),
        Some("Atlas of bounded test fixtures")
    );
    assert_eq!(
        pdf_string_to_text(info.get(b"Author").unwrap()).as_deref(),
        Some("Paper Author")
    );
    assert_eq!(
        info.get(b"EVBScanCleanup").unwrap().as_str().unwrap(),
        b"72756e"
    );
    assert!(info.get(b"Creator").is_err(), "Creator must not be copied");
    assert!(info.get(b"ModDate").is_err(), "ModDate must not be copied");
}

#[test]
fn final_overlay_preserves_local_open_action_and_skips_arbitrary_actions() {
    let two_page_instructions = TextLayerFile {
        provenance_stamp_hex: None,
        pages: (0..2)
            .map(|index| TextLayerInstruction {
                source_page_index: index,
                output_page_index: index,
                matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                filter_to_output_page: false,
                normalize_greek_micro_sign: false,
                link_only: true,
                unmapped_geometry: false,
                source_region: None,
            })
            .collect(),
    };

    // 1. Explicit destination array targeting source page 2 survives remapped to target page 2.
    let mut source = create_overlay_source_document();
    let source_page2 = *source.get_pages().get(&2).unwrap();
    let source_root = source.root_id().unwrap();
    source.get_dictionary_mut(source_root).unwrap().set(
        "OpenAction",
        Object::Array(vec![Object::Reference(source_page2), "Fit".into()]),
    );
    let mut target = create_overlay_source_document();
    let target_page2 = *target.get_pages().get(&2).unwrap();
    finalize_cleanup_copy(&mut target, &source, &two_page_instructions);
    assert_eq!(read_pdf_opening_page_index(&target).unwrap(), Some(1));
    let open_action = catalog(&target).get(b"OpenAction").unwrap().as_array().unwrap();
    assert_eq!(open_action[0].as_reference().unwrap(), target_page2);

    // 2. Indirect /GoTo action with a named destination (and a /Next JS action) keeps only the local destination.
    let mut goto_source = create_overlay_source_document();
    let goto_page2 = *goto_source.get_pages().get(&2).unwrap();
    let dests_tree = goto_source.add_object(dictionary! {
        "Names" => vec![
            Object::string_literal("OpeningLeaf"),
            Object::Array(vec![Object::Reference(goto_page2), "Fit".into()]),
        ],
    });
    let names_dict = goto_source.add_object(dictionary! { "Dests" => dests_tree });
    let next_js = goto_source.add_object(dictionary! {
        "S" => "JavaScript",
        "JS" => Object::string_literal("app.alert('drop me')"),
    });
    let goto_action = goto_source.add_object(dictionary! {
        "Type" => "Action",
        "S" => "GoTo",
        "D" => Object::string_literal("OpeningLeaf"),
        "Next" => next_js,
    });
    let goto_root = goto_source.root_id().unwrap();
    {
        let cat = goto_source.get_dictionary_mut(goto_root).unwrap();
        cat.set("Names", names_dict);
        cat.set("OpenAction", goto_action);
    }
    let mut goto_target = create_overlay_source_document();
    let goto_target_page2 = *goto_target.get_pages().get(&2).unwrap();
    finalize_cleanup_copy(&mut goto_target, &goto_source, &two_page_instructions);
    assert_eq!(read_pdf_opening_page_index(&goto_target).unwrap(), Some(1));
    let goto_open = catalog(&goto_target)
        .get(b"OpenAction")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(goto_open[0].as_reference().unwrap(), goto_target_page2);

    // 3. Local destination targeting an excluded source page is dropped.
    let one_page_instructions = TextLayerFile {
        provenance_stamp_hex: None,
        pages: vec![TextLayerInstruction {
            source_page_index: 0,
            output_page_index: 0,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            filter_to_output_page: false,
            normalize_greek_micro_sign: false,
            link_only: true,
            unmapped_geometry: false,
            source_region: None,
        }],
    };
    let mut pruned_target = create_overlay_source_document();
    finalize_cleanup_copy(&mut pruned_target, &source, &one_page_instructions);
    assert!(catalog(&pruned_target).get(b"OpenAction").is_err());
    assert_eq!(read_pdf_opening_page_index(&pruned_target).unwrap(), None);

    // 4. Non-GoTo catalog actions (e.g. /JavaScript) are not copied into assembly output.
    let mut js_source = create_overlay_source_document();
    let js_action = js_source.add_object(dictionary! {
        "S" => "JavaScript",
        "JS" => Object::string_literal("app.alert('hi')"),
    });
    let js_root = js_source.root_id().unwrap();
    js_source
        .get_dictionary_mut(js_root)
        .unwrap()
        .set("OpenAction", js_action);
    let mut js_target = create_overlay_source_document();
    finalize_cleanup_copy(&mut js_target, &js_source, &two_page_instructions);
    assert!(catalog(&js_target).get(b"OpenAction").is_err());
}

#[test]
fn cleanup_overlay_preserves_notes_replies_and_markup_at_affine_positions() {
    let mut source = create_overlay_source_document();
    let source_page = *source.get_pages().get(&1).unwrap();
    let note = source.new_object_id();
    let popup = source.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Popup", "Parent" => note,
        "P" => source_page, "Rect" => vec![15.into(), 25.into(), 40.into(), 45.into()],
    });
    source.set_object(
        note,
        dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "Name" => "Comment",
            "Rect" => vec![10.into(), 20.into(), 30.into(), 40.into()],
            "Contents" => lopdf::text_string("Cleanup note Ω"),
            "T" => Object::string_literal("Reader"), "NM" => Object::string_literal("note-id"),
            "CreationDate" => Object::string_literal("D:20261010120000Z"),
            "Popup" => popup, "P" => source_page,
        },
    );
    let reply = source.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text", "IRT" => note, "RT" => "R",
        "Rect" => vec![10.into(), 20.into(), 30.into(), 40.into()],
        "Contents" => Object::string_literal("Reply"), "P" => source_page,
    });
    let quads = source.add_object(vec![
        10.into(),
        40.into(),
        30.into(),
        40.into(),
        10.into(),
        20.into(),
        30.into(),
        20.into(),
    ]);
    let highlight = source.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Highlight", "P" => source_page,
        "Rect" => vec![10.into(), 20.into(), 30.into(), 40.into()], "QuadPoints" => quads,
    });
    let ink = source.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Ink", "P" => source_page,
        "Rect" => vec![10.into(), 20.into(), 30.into(), 40.into()],
        "InkList" => vec![Object::Array(vec![10.into(), 20.into(), 30.into(), 40.into()])],
    });
    let annots = source.add_object(vec![
        Object::Reference(note),
        Object::Reference(reply),
        Object::Reference(highlight),
        Object::Reference(ink),
        Object::Dictionary(dictionary! {
            "Subtype" => "Square", "Rect" => vec![10.into(), 20.into(), 30.into(), 40.into()],
            "ForeignProperty" => Object::string_literal("Preserved"),
        }),
    ]);
    source
        .get_dictionary_mut(source_page)
        .unwrap()
        .set("Annots", annots);
    let instructions = TextLayerFile {
        provenance_stamp_hex: None,
        pages: vec![TextLayerInstruction {
            source_page_index: 0,
            output_page_index: 1,
            matrix: [0.0, 2.0, -3.0, 0.0, 180.0, -10.0],
            filter_to_output_page: false,
            normalize_greek_micro_sign: false,
            link_only: false,
            unmapped_geometry: false,
            source_region: None,
        }],
    };
    for append in [false, true] {
        let mut target = create_overlay_source_document();
        let target_page = *target.get_pages().get(&2).unwrap();
        if append {
            let mut base_bytes = Vec::new();
            target.save_to(&mut base_bytes).unwrap();
            let mut incremental = IncrementalDocument::from_document(
                Document::load_mem(&base_bytes).unwrap(),
                base_bytes.len() as u64,
                base_bytes.last().copied(),
            );
            overlay_text_layers_incremental(&mut incremental, &source, &instructions).unwrap();
            base_bytes.extend(build_incremental_revision(&mut incremental).unwrap());
            target = Document::load_mem(&base_bytes).unwrap();
        } else {
            overlay_text_layers(&mut target, &source, &instructions).unwrap();
            let mut bytes = Vec::new();
            target.save_to(&mut bytes).unwrap();
            target = Document::load_mem(&bytes).unwrap();
        }
        finalize_cleanup_copy(&mut target, &source, &instructions);
        let annotations = get_page_annots(&target, target_page).unwrap();
        assert_eq!(annotations.len(), 6);
        let dictionaries = annotations
            .iter()
            .map(|annotation| target.dereference(annotation).unwrap().1.as_dict().unwrap())
            .collect::<Vec<_>>();
        for annotation in dictionaries.iter().filter(|annotation| annotation.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Popup")) {
            assert_eq!(
                annotation.get(b"Rect").unwrap(),
                &Object::Array(vec![60.into(), 10.into(), 120.into(), 50.into()])
            );
        }
        let note_id = annotations[0].as_reference().unwrap();
        let popup_id = dictionaries[0]
            .get(b"Popup")
            .unwrap()
            .as_reference()
            .unwrap();
        assert_eq!(
            lopdf::decode_text_string(dictionaries[0].get(b"Contents").unwrap()).unwrap(),
            "Cleanup note Ω"
        );
        assert_eq!(
            dictionaries[0].get(b"T").unwrap(),
            source.get_dictionary(note).unwrap().get(b"T").unwrap()
        );
        assert_eq!(
            dictionaries[0].get(b"NM").unwrap(),
            source.get_dictionary(note).unwrap().get(b"NM").unwrap()
        );
        assert_eq!(
            dictionaries[0].get(b"P").unwrap(),
            &Object::Reference(target_page)
        );
        assert!(annotations.iter().any(|annotation| annotation.as_reference().ok() == Some(popup_id)));
        assert_eq!(
            target
                .get_dictionary(popup_id)
                .unwrap()
                .get(b"Parent")
                .unwrap(),
            &Object::Reference(note_id)
        );
        assert_eq!(
            target
                .get_dictionary(popup_id)
                .unwrap()
                .get(b"Rect")
                .unwrap(),
            &Object::Array(vec![45.into(), 20.into(), 105.into(), 70.into()])
        );
        assert_eq!(
            dictionaries[1].get(b"IRT").unwrap(),
            &Object::Reference(note_id)
        );
        assert_eq!(
            dictionaries[2].get(b"QuadPoints").unwrap(),
            &Object::Array(vec![
                60.into(),
                10.into(),
                60.into(),
                50.into(),
                120.into(),
                10.into(),
                120.into(),
                50.into()
            ])
        );
        assert_eq!(
            dictionaries[3].get(b"InkList").unwrap(),
            &Object::Array(vec![Object::Array(vec![
                120.into(),
                10.into(),
                60.into(),
                50.into()
            ])])
        );
        assert_eq!(
            dictionaries[4].get(b"ForeignProperty").unwrap(),
            &Object::string_literal("Preserved")
        );
        assert_eq!(
            target
                .objects
                .values()
                .filter(|object| object
                    .as_dict()
                    .ok()
                    .and_then(|dictionary| dictionary.get(b"Type").ok())
                    .and_then(|value| value.as_name().ok())
                    == Some(b"Page"))
                .count(),
            2,
            "append={append}, pages={:?}",
            target.get_pages()
        );
    }
    assert_eq!(
        source.get_dictionary(note).unwrap().get(b"Rect").unwrap(),
        &Object::Array(vec![10.into(), 20.into(), 30.into(), 40.into()])
    );
}

#[test]
fn cleanup_split_keeps_notes_with_their_owner_and_markup_on_both_halves() {
    let mut source = create_overlay_source_document();
    let source_page = *source.get_pages().get(&1).unwrap();
    source
        .get_dictionary_mut(source_page)
        .unwrap()
        .remove(b"Contents");
    let note = source.new_object_id();
    let popup = source.add_object(dictionary! {
        "Subtype" => "Popup", "Parent" => note,
        "Rect" => vec![280.into(), 60.into(), 390.into(), 90.into()],
    });
    source.set_object(
        note,
        dictionary! {
            "Subtype" => "Text", "Rect" => vec![195.into(), 45.into(), 205.into(), 55.into()],
            "Contents" => Object::string_literal("Seam note"), "Popup" => popup,
        },
    );
    let reply = source.add_object(dictionary! {
        "Subtype" => "Text", "IRT" => note,
        "Rect" => vec![20.into(), 20.into(), 30.into(), 30.into()],
        "Contents" => Object::string_literal("Seam reply"),
    });
    let highlight = source.add_object(dictionary! {
        "Subtype" => "Highlight", "Rect" => vec![190.into(), 40.into(), 210.into(), 60.into()],
    });
    source.get_dictionary_mut(source_page).unwrap().set(
        "Annots",
        vec![note.into(), popup.into(), reply.into(), highlight.into()],
    );
    for append in [false, true] {
        let mut target = create_overlay_source_document();
        let first_page = *target.get_pages().get(&1).unwrap();
        let existing = target.add_object(dictionary! {
            "Subtype" => "Text", "Rect" => vec![1.into(), 1.into(), 2.into(), 2.into()],
            "Contents" => Object::string_literal("Existing target note"),
        });
        let annots = target.add_object(vec![Object::Reference(existing)]);
        target
            .get_dictionary_mut(first_page)
            .unwrap()
            .set("Annots", annots);
        let instructions = TextLayerFile {
            provenance_stamp_hex: None,
            pages: (0..2)
                .map(|output_page_index| TextLayerInstruction {
                    source_page_index: 0,
                    output_page_index,
                    matrix: [1.0, 0.0, 0.0, 1.0, -(output_page_index as f64) * 200.0, 0.0],
                    filter_to_output_page: true,
                    normalize_greek_micro_sign: false,
                    link_only: false,
                    unmapped_geometry: false,
                    source_region: None,
                })
                .collect(),
        };
        if append {
            let mut bytes = Vec::new();
            target.save_to(&mut bytes).unwrap();
            let mut incremental = IncrementalDocument::from_document(
                Document::load_mem(&bytes).unwrap(),
                bytes.len() as u64,
                bytes.last().copied(),
            );
            overlay_text_layers_incremental(&mut incremental, &source, &instructions).unwrap();
            bytes.extend(build_incremental_revision(&mut incremental).unwrap());
            target = Document::load_mem(&bytes).unwrap();
        } else {
            overlay_text_layers(&mut target, &source, &instructions).unwrap();
        }
        finalize_cleanup_copy(&mut target, &source, &instructions);
        let pages = target.get_pages();
        let left = get_page_annots(&target, pages[&1]).unwrap();
        let right = get_page_annots(&target, pages[&2]).unwrap();
        assert_eq!(left.len(), 2);
        assert_eq!(right.len(), 4);
        assert_eq!(
            target
                .get_dictionary(left[0].as_reference().unwrap())
                .unwrap()
                .get(b"Contents")
                .unwrap(),
            &Object::string_literal("Existing target note")
        );
        assert_eq!(
            target
                .get_dictionary(right[0].as_reference().unwrap())
                .unwrap()
                .get(b"Contents")
                .unwrap(),
            &Object::string_literal("Seam note")
        );
        assert_eq!(
            target
                .get_dictionary(right[2].as_reference().unwrap())
                .unwrap()
                .get(b"IRT")
                .unwrap(),
            &right[0]
        );
    }
}

#[test]
fn saved_bookmark_anchor_uses_rotated_crop_coordinates() {
    for (rotation, expected) in [
        (0, (None, 260.0)),
        (90, (Some(160.0), 80.0)),
        (180, (None, 140.0)),
        (270, (Some(360.0), 320.0)),
    ] {
        let (mut document, page_id) = create_test_document();
        let page = document.get_dictionary_mut(page_id).unwrap();
        page.set("MediaBox", vec![0.into(), 0.into(), 600.into(), 800.into()]);
        page.set(
            "CropBox",
            vec![60.into(), 80.into(), 460.into(), 320.into()],
        );
        page.set("Rotate", rotation);
        let mut input = Vec::new();
        document.save_to(&mut input).unwrap();
        let mutations = read_native_mutations_bytes(
            br#"{"bookmarks":{"totalPages":1,"untitledLabel":"Untitled","items":[{"title":"Anchor","pageIndex":0,"pageYRatio":0.25,"namedDest":null,"bold":false,"italic":false,"color":null,"items":[]}]}}"#,
        ).unwrap();
        let output =
            append_native_mutations_to_bytes(&input, &mutations, "D:20261011000000Z").unwrap();
        let loaded = Document::load_mem(&output.data).unwrap();
        let outlines = loaded
            .get_dictionary(
                loaded
                    .catalog()
                    .unwrap()
                    .get(b"Outlines")
                    .unwrap()
                    .as_reference()
                    .unwrap(),
            )
            .unwrap();
        let bookmark = loaded
            .get_dictionary(outlines.get(b"First").unwrap().as_reference().unwrap())
            .unwrap();
        let dest = bookmark.get(b"Dest").unwrap().as_array().unwrap();
        assert_eq!(dest[1].as_name().unwrap(), b"XYZ");
        match expected.0 {
            Some(left) => assert!(
                (f64::from(dest[2].as_float().unwrap()) - left).abs() < 0.01,
                "rotation {rotation}"
            ),
            None => assert!(dest[2].is_null()),
        }
        assert!(
            (f64::from(dest[3].as_float().unwrap()) - expected.1).abs() < 0.01,
            "rotation {rotation}"
        );
    }
}

#[test]
fn saved_resolved_named_bookmark_keeps_source_name() {
    let (mut document, page_id) = create_test_document();
    document.get_dictionary_mut(document.root_id().unwrap()).unwrap().set("Dests", dictionary! {"chapter" => vec![page_id.into(), Object::Name(b"FitH".to_vec()), Object::Null]});
    let mutations = read_native_mutations_bytes(&serde_json::to_vec(&serde_json::json!({"bookmarks":{
        "totalPages":1,"untitledLabel":"Untitled","items":[{"title":"Named","pageIndex":0,"pageYRatio":0.2,"namedDest":"chapter","items":[]}]
    }})).unwrap()).unwrap();
    let mut input = Vec::new(); document.save_to(&mut input).unwrap();
    let output = append_native_mutations_to_bytes(&input, &mutations, "D:20261012000000Z").unwrap();
    for saved in [Document::load_mem(&output.data).unwrap(), {
        set_bookmarks(&mut document, mutations.bookmarks.as_ref().unwrap(), None).unwrap(); document
    }] {
        let outlines = saved.get_dictionary(saved.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap()).unwrap();
        let bookmark = saved.get_dictionary(outlines.get(b"First").unwrap().as_reference().unwrap()).unwrap();
        assert_eq!(bookmark.get(b"Dest").unwrap().as_name().unwrap(), b"chapter");
    }
}

/// A three-page document whose outline item targets page 1 directly, with
/// `chapter-two` defined either in catalog `/Dests` or in `/Names /Dests`.
fn create_chapter_two_outline(legacy_dests: bool) -> Document {
    let mut document = create_opening_page_test_document(3);
    let pages: Vec<ObjectId> = document.get_pages().into_values().collect();
    let outlines_id = document.new_object_id();
    let item = document.add_object(dictionary! {
        "Title" => Object::string_literal("Chapter"), "Parent" => outlines_id,
        "Dest" => vec![pages[0].into(), Object::Name(b"Fit".to_vec())],
    });
    document.set_object(outlines_id, dictionary! {"Type" => "Outlines", "First" => item, "Last" => item, "Count" => 1});
    let target: Object = vec![pages[2].into(), Object::Name(b"Fit".to_vec())].into();
    let catalog = document.get_dictionary_mut(document.root_id().unwrap()).unwrap();
    catalog.set("Outlines", outlines_id);
    match legacy_dests {
        true => catalog.set("Dests", dictionary! {"chapter-two" => target}),
        false => catalog.set("Names", dictionary! {"Dests" => dictionary! {
            "Names" => vec![Object::string_literal("chapter-two"), target],
        }}),
    }
    document
}

#[test]
fn saved_named_dest_matches_the_table_that_defines_it() {
    for (legacy_dests, expected) in [
        (true, Object::Name(b"chapter-two".to_vec())),
        (false, Object::string_literal("chapter-two")),
    ] {
        for append in [false, true] {
            let mut document = create_chapter_two_outline(legacy_dests);
            let mut items = serde_json::to_value(read_pdf_outline(&document, true).unwrap()).unwrap();
            items[0]["namedDest"] = "chapter-two".into();
            items[0]["pageIndex"] = serde_json::Value::Null;
            let mutations = read_native_mutations_bytes(&serde_json::to_vec(&serde_json::json!({"bookmarks": {
                "totalPages": 3, "untitledLabel": "Untitled", "items": items,
            }})).unwrap()).unwrap();
            let saved = if append {
                let mut input = Vec::new();
                document.save_to(&mut input).unwrap();
                Document::load_mem(&append_native_mutations_to_bytes(&input, &mutations, "D:20261012000000Z").unwrap().data).unwrap()
            } else {
                set_bookmarks(&mut document, mutations.bookmarks.as_ref().unwrap(), None).unwrap();
                document
            };
            assert_eq!(outline_targets(&saved)[0].1, Some(expected.clone()), "legacy {legacy_dests} append {append}");
            let reread = read_pdf_outline(&saved, true).unwrap();
            assert_eq!((reread[0].named_dest.as_deref(), reread[0].page_index), (Some("chapter-two"), Some(2)));
        }
    }
}

#[test]
fn saved_bookmark_refuses_a_page_dictionary_outside_the_page_tree() {
    let (mut document, page_id) = create_test_document();
    let orphan = document.add_object(document.get_dictionary(page_id).unwrap().clone());
    for name in [serde_json::Value::Null, serde_json::json!(""), serde_json::json!("  ")] {
    let mutations = read_native_mutations_bytes(&serde_json::to_vec(&serde_json::json!({"bookmarks":{
        "totalPages":1,"untitledLabel":"Untitled","items":[{"title":"Deleted","pageIndex":null,"namedDest":name,
        "originalDestination":{"sourceTarget":{"num":orphan.0,"gen":orphan.1},"kind":"Fit","coordinates":[]},"items":[]}]
    }})).unwrap()).unwrap();
    let mut input = Vec::new(); document.save_to(&mut input).unwrap();
    let error = append_native_mutations_to_bytes(&input, &mutations, "D:20261012000000Z").err().unwrap();
    assert!(error.to_string().contains("not in the current page tree"));
    assert!(set_bookmarks(&mut document, mutations.bookmarks.as_ref().unwrap(), None).is_err());
    }
}

#[test]
fn saved_bookmark_preserves_original_destination_before_lookup() {
    for (kind, coordinates) in [
        ("XYZ", serde_json::json!([null, null, null])), ("FitH", serde_json::json!([null])),
        ("FitR", serde_json::json!([100, 200, 500, 600])), ("Fit", serde_json::json!([])),
        ("FitV", serde_json::json!([null])), ("FitB", serde_json::json!([])),
        ("FitBH", serde_json::json!([25])), ("FitBV", serde_json::json!([null])),
    ] {
        let (mut document, page_id) = create_test_document();
        let mut input = Vec::new(); document.save_to(&mut input).unwrap();
        for source_target in [serde_json::json!({"num": page_id.0, "gen": page_id.1}), serde_json::json!(0)] {
            let mutations = read_native_mutations_bytes(&serde_json::to_vec(&serde_json::json!({"bookmarks":{
                "totalPages":1, "untitledLabel":"Untitled", "items":[{"title":"Renamed", "pageIndex":null, "namedDest":null,
                "originalDestination":{"sourceTarget":source_target,"kind":kind,"coordinates":coordinates},
                "bold":true,"italic":false,"color":null,"items":[]}]
            }})).unwrap()).unwrap();
            let output = append_native_mutations_to_bytes(&input, &mutations, "D:20261011000000Z").unwrap();
            let loaded = Document::load_mem(&output.data).unwrap();
            let outlines = loaded.get_dictionary(loaded.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap()).unwrap();
            let bookmark = loaded.get_dictionary(outlines.get(b"First").unwrap().as_reference().unwrap()).unwrap();
            let destination = bookmark.get(b"Dest").unwrap().as_array().unwrap();
            assert_eq!(destination[0].as_reference().unwrap(), page_id);
            assert_eq!(destination[1].as_name().unwrap(), kind.as_bytes());
            for (actual, expected) in destination.iter().skip(2).zip(coordinates.as_array().unwrap()) {
                if expected.is_null() {assert!(actual.is_null(), "{kind}");}
                else {assert_eq!(f64::from(actual.as_float().unwrap()), expected.as_f64().unwrap());}
            }
        }
    }
}

/// Outline projection fixture covering explicit kinds, a name, and remote,
/// launch and URI actions, one of them behind a reference. A local name
/// `remote-chapter` must not capture the GoToR destination of the same name.
fn create_source_intent_outline() -> (Document, ObjectId) {
    let (mut document, page_id) = create_test_document();
    let uri_action = document.add_object(dictionary! {
        "S" => "URI",
        "URI" => Object::String(b"https://example.org/a?b=1".to_vec(), StringFormat::Hexadecimal),
    });
    let fit = |kind: &str| vec![page_id.into(), Object::Name(kind.as_bytes().to_vec())];
    let items = [
        ("Fit", dictionary! {"Dest" => fit("Fit")}),
        ("Named", dictionary! {"Dest" => Object::string_literal("chapter")}),
        ("GoTo", dictionary! {"A" => dictionary! {"S" => "GoTo", "D" => fit("FitB")}}),
        ("Remote", dictionary! {"A" => dictionary! {
            "S" => "GoToR",
            "F" => Object::string_literal("other.pdf"),
            "D" => Object::string_literal("remote-chapter"),
            "NewWindow" => true,
        }}),
        ("Launch", dictionary! {"A" => dictionary! {
            "S" => "Launch",
            "F" => Object::string_literal("tool.exe"),
            "Win" => dictionary! {"F" => Object::string_literal("tool.exe"), "P" => Object::string_literal("-x 1.5")},
        }}),
        ("Uri", dictionary! {"A" => uri_action}),
    ];
    let outlines_id = document.new_object_id();
    let ids = items.iter().map(|_| document.new_object_id()).collect::<Vec<_>>();
    for (index, (title, mut item)) in items.into_iter().enumerate() {
        item.set("Title", Object::string_literal(title));
        item.set("Parent", outlines_id);
        if let Some(next) = ids.get(index + 1) {
            item.set("Next", *next);
        }
        document.set_object(ids[index], item);
    }
    document.set_object(outlines_id, dictionary! {
        "Type" => "Outlines", "First" => ids[0], "Last" => *ids.last().unwrap(), "Count" => 6,
    });
    let catalog = document.get_dictionary_mut(document.root_id().unwrap()).unwrap();
    catalog.set("Outlines", outlines_id);
    catalog.set("Dests", dictionary! {"chapter" => fit("FitH"), "remote-chapter" => fit("Fit")});
    (document, page_id)
}

fn outline_targets(document: &Document) -> Vec<(String, Option<Object>, Option<Object>)> {
    let outlines = document.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap();
    let mut next = document.get_dictionary(outlines).unwrap().get(b"First").ok().cloned();
    let mut targets = Vec::new();
    while let Some(Ok(id)) = next.map(|value| value.as_reference()) {
        let item = document.get_dictionary(id).unwrap();
        let resolve = |key: &[u8]| item.get(key).ok().map(|value| document.dereference(value).unwrap().1.clone());
        let title = lopdf::decode_text_string(item.get(b"Title").unwrap()).unwrap();
        targets.push((title, resolve(b"Dest"), resolve(b"A")));
        next = item.get(b"Next").ok().cloned();
    }
    targets
}

#[test]
fn read_outline_keeps_source_names_and_actions_other_than_go_to() {
    let (document, _page_id) = create_source_intent_outline();
    let outline = read_pdf_outline(&document, true).unwrap();
    let summary = outline
        .iter()
        .map(|item| (item.title.as_str(), item.page_index, item.named_dest.as_deref(), item.original_action.is_some()))
        .collect::<Vec<_>>();
    assert_eq!(summary, [
        ("Fit", Some(0), None, false),
        ("Named", Some(0), Some("chapter"), false),
        ("GoTo", Some(0), None, false),
        ("Remote", None, None, true),
        ("Launch", None, None, true),
        ("Uri", None, None, true),
    ]);
    assert!(outline[1].original_destination.is_none(), "a kept name stays the target");
    let combined = read_pdf_outline(&document, false).unwrap();
    assert_eq!(combined[1].named_dest, None, "a combine resolves names it cannot carry");
    assert_eq!(combined[1].page_index, Some(0));
    assert_eq!(combined[3].original_action, outline[3].original_action);
}

#[test]
fn read_outline_keeps_each_destination_kind_and_omits_only_malformed_originals() {
    use evb_native_support::pdf_catalog::BookmarkDestinationKind::{FitBV, FitR, XYZ};
    let (mut document, page_id) = create_test_document();
    let name = |kind: &str| Object::Name(kind.as_bytes().to_vec());
    let destinations = [
        vec![name("XYZ"), Object::Null, 700.into(), Object::Null],
        vec![name("FitR"), 10.into(), 20.into(), Object::Real(30.5), 40.into()],
        vec![name("FitBV"), Object::Null],
        vec![name("FitH")],
        vec![name("FitH"), Object::string_literal("top")],
        vec![name("FitH"), Object::Real(f32::INFINITY)],
        vec![name("Zoom"), 1.into()],
    ];
    let outlines_id = document.new_object_id();
    let ids = destinations.iter().map(|_| document.new_object_id()).collect::<Vec<_>>();
    for (index, destination) in destinations.into_iter().enumerate() {
        let mut item = dictionary! {"Title" => Object::string_literal(format!("Item {index}")), "Parent" => outlines_id};
        item.set("Dest", [vec![Object::Reference(page_id)], destination].concat());
        if let Some(next) = ids.get(index + 1) {
            item.set("Next", *next);
        }
        document.set_object(ids[index], item);
    }
    document.set_object(outlines_id, dictionary! {"Type" => "Outlines", "First" => ids[0], "Last" => *ids.last().unwrap()});
    let catalog_id = document.root_id().unwrap();
    document.get_dictionary_mut(catalog_id).unwrap().set("Outlines", outlines_id);

    let outline = read_pdf_outline(&document, true).unwrap();
    let originals = outline
        .iter()
        .map(|item| item.original_destination.as_ref().map(|destination| (destination.kind, destination.coordinates.clone())))
        .collect::<Vec<_>>();
    assert_eq!(originals, [
        Some((XYZ, vec![None, Some(700.0), None])),
        Some((FitR, vec![Some(10.0), Some(20.0), Some(30.5), Some(40.0)])),
        Some((FitBV, vec![None])),
        None,
        None,
        None,
        None,
    ]);
    assert!(outline.iter().all(|item| item.page_index == Some(0)), "a malformed original keeps its bookmark");
}

#[test]
fn saved_outline_writes_untouched_actions_and_names_back_unchanged() {
    for append in [false, true] {
        let (mut document, _page_id) = create_source_intent_outline();
        let source = outline_targets(&document);
        let mut items = serde_json::to_value(read_pdf_outline(&document, true).unwrap()).unwrap();
        items[0]["title"] = "Fit renamed".into();
        let mutations = read_native_mutations_bytes(&serde_json::to_vec(&serde_json::json!({"bookmarks": {
            "totalPages": 1, "untitledLabel": "Untitled", "items": items,
        }})).unwrap()).unwrap();
        let saved = if append {
            let mut input = Vec::new();
            document.save_to(&mut input).unwrap();
            Document::load_mem(&append_native_mutations_to_bytes(&input, &mutations, "D:20261012000000Z").unwrap().data).unwrap()
        } else {
            set_bookmarks(&mut document, mutations.bookmarks.as_ref().unwrap(), None).unwrap();
            document
        };
        let mut expected = source;
        expected[0].0 = "Fit renamed".to_string();
        // The renamed item keeps its target, a name stays a name, and a GoTo
        // action is written as the destination it names. A name defined only
        // in catalog /Dests is written as a name object, which resolves there.
        expected[1].1 = Some(Object::Name(b"chapter".to_vec()));
        expected[2] = ("GoTo".to_string(), expected[2].2.as_ref().map(|action| action.as_dict().unwrap().get(b"D").unwrap().clone()), None);
        assert_eq!(outline_targets(&saved), expected, "append {append}");
    }
}

#[test]
fn read_outline_bounds_and_refuses_unrepresentable_actions() {
    let (mut document, page_id) = create_source_intent_outline();
    let first = document.get_dictionary(document.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap()).unwrap().get(b"First").unwrap().as_reference().unwrap();
    for action in [
        dictionary! {"S" => "GoToR", "F" => page_id},
        dictionary! {"S" => "URI", "URI" => Object::String(vec![b'a'; 20_000], StringFormat::Literal)},
        (0..20).fold(dictionary! {"S" => "Named"}, |inner, _| dictionary! {"S" => "Next", "Next" => inner}),
    ] {
        let item = document.get_dictionary_mut(first).unwrap();
        item.remove(b"Dest");
        item.set("A", action);
        let outline = read_pdf_outline(&document, true).unwrap();
        assert_eq!((outline[0].page_index, &outline[0].original_action), (None, &None));
    }
    let oversized = serde_json::json!({"dict": [["S", {"name": "URI"}], ["URI", {"literal": vec![97; 20_000]}]]});
    let error = read_native_mutations_bytes(&serde_json::to_vec(&serde_json::json!({"bookmarks": {
        "totalPages": 1, "untitledLabel": "Untitled", "items": [{"title": "Big", "pageIndex": null, "originalAction": oversized, "items": []}],
    }})).unwrap())
    .and_then(|mutations| set_bookmarks(&mut document, mutations.bookmarks.as_ref().unwrap(), None));
    assert!(error.unwrap_err().to_string().contains("size ceiling"));
}

#[test]
fn document_catalog_reads_each_part_whatever_happens_to_the_other() {
    let (mut document, _page_id) = create_source_intent_outline();
    let root_id = document.root_id().unwrap();
    let mut deep_node = document.add_object(dictionary! {"Nums" => vec![0.into(), dictionary! {"S" => "r"}.into()]});
    for _ in 0..260 {
        deep_node = document.add_object(dictionary! {"Kids" => vec![Object::Reference(deep_node)]});
    }
    let catalog = document.get_dictionary_mut(root_id).unwrap();
    catalog.set("PageLabels", Object::Reference(deep_node));
    let parts = serde_json::to_value(read_pdf_document_catalog(&document)).unwrap();
    assert_eq!(parts["bookmarks"].as_array().unwrap().len(), 6);
    assert!(parts["pageLabelsError"].is_string() && parts.get("pageLabels").is_none());

    let catalog = document.get_dictionary_mut(root_id).unwrap();
    catalog.set("PageLabels", dictionary! {"Nums" => vec![0.into(), dictionary! {"S" => "r"}.into()]});
    catalog.set("Outlines", Object::Integer(5));
    let parts = serde_json::to_value(read_pdf_document_catalog(&document)).unwrap();
    assert_eq!(parts["pageLabels"][0]["style"], "r");
    assert!(parts["bookmarksError"].is_string() && parts.get("bookmarks").is_none());
}

#[test]
fn dangling_destination_stays_local_to_its_entry() {
    let (mut document, _page_id) = create_source_intent_outline();
    let outlines = document.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap();
    let first = document.get_dictionary(outlines).unwrap().get(b"First").unwrap().as_reference().unwrap();
    let item = document.get_dictionary_mut(first).unwrap();
    item.set("Dest", Object::Reference((9999, 0)));
    let parts = serde_json::to_value(read_pdf_document_catalog(&document)).unwrap();
    let titles = parts["bookmarks"].as_array().unwrap().iter().map(|item| item["title"].as_str().unwrap()).collect::<Vec<_>>();
    assert_eq!(titles, ["Fit", "Named", "GoTo", "Remote", "Launch", "Uri"], "{parts}");
    assert!(parts["bookmarks"][0]["pageIndex"].is_null() && parts["bookmarks"][0].get("originalDestination").is_none());
    assert_eq!(parts["bookmarks"][1]["namedDest"], "chapter");
}
fn save_outline_entries(document: &mut Document, items: serde_json::Value, append: bool) -> Document {
    let mutations = read_native_mutations_bytes(&serde_json::to_vec(&serde_json::json!({"bookmarks": {
        "totalPages": 1, "untitledLabel": "Untitled", "items": items,
    }})).unwrap()).unwrap();
    if append {
        let mut input = Vec::new();
        document.save_to(&mut input).unwrap();
        Document::load_mem(&append_native_mutations_to_bytes(&input, &mutations, "D:20261012000000Z").unwrap().data).unwrap()
    } else {
        set_bookmarks(document, mutations.bookmarks.as_ref().unwrap(), None).unwrap();
        document.clone()
    }
}

#[test]
fn saved_unicode_named_destination_keeps_its_bytes() {
    for append in [false, true] {
        let (mut document, page_id) = create_test_document();
        let key = Object::String(encode_pdf_text_string("caf\u{e9}"), StringFormat::Hexadecimal);
        let outlines_id = document.new_object_id();
        let item = document.add_object(dictionary! {
            "Title" => Object::string_literal("Named"), "Parent" => outlines_id, "Dest" => key.clone(),
        });
        document.set_object(outlines_id, dictionary! {"Type" => "Outlines", "First" => item, "Last" => item, "Count" => 1});
        let catalog = document.get_dictionary_mut(document.root_id().unwrap()).unwrap();
        catalog.set("Outlines", outlines_id);
        catalog.set("Names", dictionary! {"Dests" => dictionary! {
            "Names" => vec![key.clone(), vec![page_id.into(), Object::Name(b"FitH".to_vec()), Object::Null].into()],
        }});
        let mut items = serde_json::to_value(read_pdf_outline(&document, true).unwrap()).unwrap();
        assert_eq!(items[0]["namedDest"], "caf\u{e9}");
        items[0]["title"] = "Named renamed".into();
        items.as_array_mut().unwrap().push(serde_json::json!({"title": "Typed", "pageIndex": null, "namedDest": "na\u{ef}ve", "items": []}));
        let saved = save_outline_entries(&mut document, items, append);
        let targets = outline_targets(&saved);
        assert_eq!(targets[0].1, Some(key), "append {append}");
        assert_eq!(targets[1].1, Some(Object::String(encode_pdf_text_string("na\u{ef}ve"), StringFormat::Hexadecimal)));
    }
}

#[test]
fn saved_untouched_names_keep_their_name_tree_bytes() {
    // A PDFDocEncoding name and an ASCII name in UTF-16 decode to text the
    // writer would encode differently, and a name with surrounding spaces is
    // not one to trim; readers match the key by its bytes.
    let cases = [
        ("caf\u{e9}", Object::String(b"caf\xe9".to_vec(), StringFormat::Literal)),
        ("chapter", Object::String(encode_pdf_text_string("chapter"), StringFormat::Hexadecimal)),
        (" intro ", Object::string_literal(" intro ")),
    ];
    for ((name, key), append) in cases.into_iter().flat_map(|case| [(case.clone(), false), (case, true)]) {
        let (mut document, page_id) = create_test_document();
        let outlines_id = document.new_object_id();
        let chapter = document.add_object(dictionary! {
            "Title" => Object::string_literal("Chapter"), "Parent" => outlines_id,
            "Dest" => vec![page_id.into(), Object::Name(b"Fit".to_vec())],
        });
        let named = document.add_object(dictionary! {
            "Title" => Object::string_literal("Named"), "Parent" => outlines_id, "Prev" => chapter, "Dest" => key.clone(),
        });
        document.get_dictionary_mut(chapter).unwrap().set("Next", named);
        document.set_object(outlines_id, dictionary! {"Type" => "Outlines", "First" => chapter, "Last" => named, "Count" => 2});
        let catalog = document.get_dictionary_mut(document.root_id().unwrap()).unwrap();
        catalog.set("Outlines", outlines_id);
        catalog.set("Names", dictionary! {"Dests" => dictionary! {
            "Names" => vec![key.clone(), vec![page_id.into(), Object::Name(b"FitH".to_vec()), Object::Null].into()],
        }});
        let mut items = serde_json::to_value(read_pdf_outline(&document, true).unwrap()).unwrap();
        assert_eq!(items[1]["namedDest"], name);
        items[0]["title"] = "Chapter renamed".into();
        let mut edited = items[1].clone();
        edited["title"] = "Edited".into();
        edited["namedDest"] = "edited".into();
        items.as_array_mut().unwrap().push(edited);
        let saved = save_outline_entries(&mut document, items, append);
        let targets = outline_targets(&saved);
        assert_eq!(targets[1].1, Some(key), "{name} append {append}");
        assert_eq!(targets[2].1, Some(Object::string_literal("edited")), "{name} append {append}");
        let reread = read_pdf_outline(&saved, true).unwrap();
        assert_eq!((reread[1].named_dest.as_deref(), reread[1].page_index), (Some(name), Some(0)));
    }
}

#[test]
fn saved_go_to_r_keeps_an_indirect_file_specification() {
    for append in [false, true] {
        let (mut document, _page_id) = create_test_document();
        let filespec = dictionary! {
            "Type" => "Filespec", "F" => Object::string_literal("chapter-two.pdf"),
            "UF" => Object::String(encode_pdf_text_string("chapter-two.pdf"), StringFormat::Hexadecimal),
        };
        let filespec_id = document.add_object(filespec.clone());
        let embedded = document.add_object(Stream::new(dictionary! {}, b"attached".to_vec()));
        let outlines_id = document.new_object_id();
        let action = |file: Object| dictionary! {"S" => "GoToR", "F" => file, "D" => vec![0.into(), Object::Name(b"Fit".to_vec())]};
        let remote = document.add_object(dictionary! {"Title" => Object::string_literal("Remote"), "Parent" => outlines_id, "A" => action(filespec_id.into())});
        let streamed = document.add_object(dictionary! {"Title" => Object::string_literal("Streamed"), "Parent" => outlines_id, "Prev" => remote,
            "A" => action(dictionary! {"Type" => "Filespec", "F" => Object::string_literal("a.pdf"), "EF" => dictionary! {"F" => embedded}}.into())});
        document.get_dictionary_mut(remote).unwrap().set("Next", streamed);
        document.set_object(outlines_id, dictionary! {"Type" => "Outlines", "First" => remote, "Last" => streamed, "Count" => 2});
        document.get_dictionary_mut(document.root_id().unwrap()).unwrap().set("Outlines", outlines_id);
        let mut items = serde_json::to_value(read_pdf_outline(&document, true).unwrap()).unwrap();
        assert!(items[0]["originalAction"].is_object() && items[1].get("originalAction").is_none(), "{items}");
        items[1]["title"] = "Streamed renamed".into();
        let saved = save_outline_entries(&mut document, items, append);
        let targets = outline_targets(&saved);
        assert_eq!(targets[0].2, Some(Object::Dictionary(action(filespec.clone().into()))), "append {append}");
        assert_eq!(targets[1].2, None);
    }
}

#[test]
fn accepted_named_and_pending_targets_resolve_without_dropping_unknown_entries() {
    use evb_native_support::pdf_catalog::BookmarkSourceTarget;
    let (mut document, page_id) = create_test_document();
    let root_id = document
        .trailer
        .get(b"Root")
        .unwrap()
        .as_reference()
        .unwrap();
    let destination = Object::Array(vec![
        Object::Reference(page_id),
        Object::Name(b"Fit".to_vec()),
    ]);
    document.get_dictionary_mut(root_id).unwrap().set("Names", dictionary! {
        "Dests" => dictionary! { "Names" => vec![Object::String(vec![0xe9], StringFormat::Hexadecimal), destination] }
    });
    let mut items: Vec<BookmarkEntry> = serde_json::from_value(serde_json::json!([
        {"title":"Accepted name", "pageIndex":null, "namedDest":"é", "items":[]},
        {"title":"Pending", "pageIndex":null, "originalDestination":{"kind":"Fit", "sourceTarget":{"num":page_id.0,"gen":page_id.1},"coordinates":[]},"items":[
            {"title":"Nested missing", "pageIndex":null, "originalDestination":{"kind":"Fit","sourceTarget":{"num":9999,"gen":0},"coordinates":[]},"items":[]},
            {"title":"Nested pending", "pageIndex":null, "originalDestination":{"kind":"Fit","sourceTarget":{"num":page_id.0,"gen":page_id.1},"coordinates":[]},"items":[]}
        ]},
        {"title":"Unknown", "pageIndex":null, "namedDest":"missing", "items":[]},
        {"title":"Missing ref", "pageIndex":null, "originalDestination":{"kind":"Fit","sourceTarget":{"num":9999,"gen":0},"coordinates":[]},"items":[]}
    ])).unwrap();
    let unknown = items[2..].to_vec();
    crate::outline::names::resolve_bookmark_source_targets(&document, &mut items).unwrap();
    assert_eq!(items[0].page_index, Some(0));
    assert_eq!(items[0].named_dest.as_deref(), Some("é"));
    assert_eq!(items[1].page_index, Some(0));
    assert_eq!(
        items[1]
            .original_destination
            .as_ref()
            .unwrap()
            .source_target,
        BookmarkSourceTarget::PageIndex(0)
    );
    assert_eq!(items[1].items[0].page_index, None);
    assert_eq!(items[1].items[1].page_index, Some(0));
    assert_eq!(items[2..], unknown);
    document
        .get_dictionary_mut(root_id)
        .unwrap()
        .set("Names", Object::Reference((9999, 0)));
    let mut unreadable = unknown.clone();
    crate::outline::names::resolve_bookmark_source_targets(&document, &mut unreadable).unwrap();
    assert_eq!(unreadable, unknown);
}

#[test]
fn cloned_graph_moves_a_referenced_annotation_once_its_geometry_is_copied() {
    let mut source = Document::with_version("1.7");
    let rect = source.add_object(vec![10.into(), 20.into(), 30.into(), 40.into()]);
    let quads = source.add_object(vec![
        10.into(),
        40.into(),
        30.into(),
        40.into(),
        10.into(),
        20.into(),
        30.into(),
        20.into(),
    ]);
    let annotation = source.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Highlight", "Rect" => rect, "QuadPoints" => quads,
    });
    let holder = Object::Dictionary(dictionary! {"Nested" => annotation});
    let mut target = Document::with_version("1.7");
    let mut copied = HashMap::new();
    let cloned = crate::text_layer::clone_object_graph(
        &source,
        &mut target,
        &holder,
        &mut copied,
        (&[], &|_| Ok(None)),
        &|target: &mut Document, annotation: &mut Dictionary| {
            crate::split_pages::transform_annotation_geometry(
                target,
                annotation,
                [1.0, 0.0, 0.0, 1.0, 5.0, 7.0],
                None,
                0,
            )
        },
    )
    .unwrap();
    let nested = cloned.as_dict().unwrap().get(b"Nested").unwrap();
    let nested = target.dereference(nested).unwrap().1.as_dict().unwrap();
    let numbers = |key: &[u8]| -> Vec<f64> {
        target
            .dereference(nested.get(key).unwrap())
            .unwrap()
            .1
            .as_array()
            .unwrap()
            .iter()
            .map(|value| f64::from(value.as_float().unwrap()))
            .collect()
    };
    assert_eq!(numbers(b"Rect"), [15.0, 27.0, 35.0, 47.0]);
    assert_eq!(
        numbers(b"QuadPoints"),
        [15.0, 47.0, 35.0, 47.0, 15.0, 27.0, 35.0, 27.0]
    );
}

#[test]
fn set_page_labels_still_rejects_authored_out_of_bounds_and_invalid_ranges() {
    let (mut document, _) = create_test_document();
    for bad in [
        PageLabelRange {
            start_page: 0,
            style: Some("D".to_string()),
            prefix: String::new(),
            start_number: 1,
        },
        PageLabelRange {
            start_page: 2,
            style: Some("D".to_string()),
            prefix: String::new(),
            start_number: 1,
        },
        PageLabelRange {
            start_page: 1,
            style: Some("D".to_string()),
            prefix: String::new(),
            start_number: 0,
        },
        PageLabelRange {
            start_page: 1,
            style: Some("X".to_string()),
            prefix: String::new(),
            start_number: 1,
        },
    ] {
        let err = set_page_labels(
            &mut document,
            &PageLabelsMutation {
                total_pages: 1,
                ranges: vec![bad],
            },
            false,
        )
        .unwrap_err();
        let native = err.downcast_ref::<NativeError>().unwrap();
        assert_eq!(native.code, NativeErrorCode::InvalidRequest);
    }
}

#[test]
fn page_labels_postconditions_reject_injected_out_of_range_keys_in_full_and_continuation_modes() {
    let mut document = create_overlay_source_document();
    let valid_mutation = PageLabelsMutation {
        total_pages: 2,
        ranges: vec![PageLabelRange {
            start_page: 1,
            style: Some("R".to_string()),
            prefix: "P-".to_string(),
            start_number: 1,
        }],
    };
    set_page_labels(&mut document, &valid_mutation, false).unwrap();
    validate_page_labels_document_postconditions(&document, &valid_mutation).unwrap();

    // Inject an out-of-range raw key (5 >= total_pages 2) directly into /PageLabels /Nums.
    let root_id = document.root_id().unwrap();
    document.get_dictionary_mut(root_id).unwrap().set(
        "PageLabels",
        dictionary! {
            "Nums" => vec![
                Object::Integer(0),
                dictionary! {
                    "Type" => "PageLabel",
                    "S" => "R",
                    "P" => Object::String(encode_pdf_text_string("P-"), StringFormat::Hexadecimal),
                }
                .into(),
                Object::Integer(5),
                dictionary! {
                    "Type" => "PageLabel",
                    "P" => Object::String(encode_pdf_text_string("Late "), StringFormat::Hexadecimal),
                }
                .into(),
            ],
        },
    );

    let full_err =
        validate_page_labels_document_postconditions(&document, &valid_mutation).unwrap_err();
    assert!(
        full_err.to_string().contains("exceeds valid page range"),
        "{full_err}"
    );

    // Continuation postcondition must also reject out-of-range keys even when
    // they lie outside the continuation's requested fragment.
    let frag_err =
        validate_page_labels_fragment_postconditions(&document, &valid_mutation).unwrap_err();
    assert!(
        frag_err.to_string().contains("exceeds valid page range"),
        "{frag_err}"
    );
}

#[test]
fn bookmark_dto_prunes_only_page_referencing_next_sub_actions_keeping_uri_and_named_roots() {
    let (mut document, page_id) = create_test_document();
    let outlines_id = document.new_object_id();
    let uri_item = document.add_object(dictionary! {
        "Title" => Object::string_literal("URI with Next"),
        "Parent" => outlines_id,
        "A" => dictionary! {
            "S" => "URI",
            "URI" => Object::string_literal("https://example.invalid/"),
            "Next" => vec![
                dictionary! {
                    "S" => "GoTo",
                    "D" => vec![Object::Reference(page_id), "Fit".into()],
                }.into(),
                dictionary! {
                    "S" => "Named",
                    "N" => "FirstPage",
                }.into(),
            ],
        },
    });
    let named_item = document.add_object(dictionary! {
        "Title" => Object::string_literal("Named plus go-to"),
        "Parent" => outlines_id,
        "Prev" => uri_item,
        "A" => dictionary! {
            "S" => "Named",
            "N" => "FirstPage",
            "Next" => dictionary! {
                "S" => "GoTo",
                "D" => vec![Object::Reference(page_id), "Fit".into()],
            },
        },
    });
    document
        .get_dictionary_mut(uri_item)
        .unwrap()
        .set("Next", named_item);
    document.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => uri_item,
            "Last" => named_item,
            "Count" => 2,
        },
    );
    let root_id = document.root_id().unwrap();
    document
        .get_dictionary_mut(root_id)
        .unwrap()
        .set("Outlines", outlines_id);

    let outline = read_pdf_outline(&document, true).unwrap();
    assert_eq!(outline.len(), 2);

    // URI root survives with only the valid Named /Next sibling retained.
    let uri_action = bookmark_action_object(outline[0].original_action.as_ref().unwrap())
        .unwrap()
        .as_dict()
        .unwrap()
        .clone();
    assert_eq!(uri_action.get(b"S").unwrap().as_name().unwrap(), b"URI");
    let kept_next = uri_action.get(b"Next").unwrap().as_dict().unwrap();
    assert_eq!(kept_next.get(b"S").unwrap().as_name().unwrap(), b"Named");
    assert_eq!(
        kept_next.get(b"N").unwrap().as_name().unwrap(),
        b"FirstPage"
    );

    // Named root survives with its page-referencing GoTo /Next pruned.
    let named_action = bookmark_action_object(outline[1].original_action.as_ref().unwrap())
        .unwrap()
        .as_dict()
        .unwrap()
        .clone();
    assert_eq!(named_action.get(b"S").unwrap().as_name().unwrap(), b"Named");
    assert!(named_action.get(b"Next").is_err());
}

fn create_opening_page_test_document(page_count: u32) -> Document {
    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let kids: Vec<Object> = (0..page_count)
        .map(|_| {
            Object::Reference(document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
            }))
        })
        .collect();
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => i64::from(page_count),
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    document
}

#[test]
fn appends_and_clears_opening_page_open_action_incrementally() {
    let input_path = temp_pdf_path("opening-page-input");
    let set_path = temp_pdf_path("opening-page-set");
    let clear_path = temp_pdf_path("opening-page-clear");
    let mut source = create_opening_page_test_document(3);
    let mut original_bytes = Vec::new();
    source.save_to(&mut original_bytes).unwrap();
    write(&input_path, &original_bytes).unwrap();
    write(&set_path, &original_bytes).unwrap();

    // Initially no /OpenAction -> openingPageIndex is null.
    let (file, len) = open_source_file(&input_path).unwrap();
    let initial_source = SourcePdf::open_catalog_projection(file, len, true).unwrap();
    let initial_catalog = read_pdf_document_catalog_with_opening_page(&initial_source.document);
    assert!(initial_catalog["openingPageIndex"].is_null());

    // Set opening page to page 2 (zero-based index 1) via incremental append.
    append_native_mutations(
        &input_path,
        &set_path,
        &NativeMutationsFile {
            opening_page: Some(OpeningPageMutation {
                total_pages: 3,
                page_index: Some(1),
            }),
            ..Default::default()
        },
        "D:20260609123456+03'00'",
    )
    .unwrap();

    let set_bytes = read(&set_path).unwrap();
    assert!(set_bytes.starts_with(&original_bytes));
    let loaded_set = Document::load(&set_path).unwrap();
    let page2_id = *loaded_set.get_pages().get(&2).unwrap();
    let open_action = catalog(&loaded_set)
        .get(b"OpenAction")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(open_action[0], Object::Reference(page2_id));
    assert_eq!(open_action[1].as_name().unwrap(), b"XYZ");
    assert!(open_action[2].is_null());
    assert!(open_action[3].is_null());
    assert!(open_action[4].is_null());

    let (file, len) = open_source_file(&set_path).unwrap();
    let set_source = SourcePdf::open_catalog_projection(file, len, true).unwrap();
    let set_catalog = read_pdf_document_catalog_with_opening_page(&set_source.document);
    assert_eq!(set_catalog["openingPageIndex"], 1);

    // Clearing via page_index: Some(0) (page 1 default) removes /OpenAction.
    write(&clear_path, &set_bytes).unwrap();
    append_native_mutations(
        &set_path,
        &clear_path,
        &NativeMutationsFile {
            opening_page: Some(OpeningPageMutation {
                total_pages: 3,
                page_index: Some(0),
            }),
            ..Default::default()
        },
        "D:20260609123457+03'00'",
    )
    .unwrap();

    let loaded_clear = Document::load(&clear_path).unwrap();
    assert!(catalog(&loaded_clear).get(b"OpenAction").is_err());
    assert_eq!(read_pdf_opening_page_index(&loaded_clear).unwrap(), None);

    let _ = remove_file(input_path);
    let _ = remove_file(set_path);
    let _ = remove_file(clear_path);
}

#[test]
fn reads_opening_page_from_goto_actions_named_dests_and_ignores_non_goto() {
    let mut document = create_opening_page_test_document(3);
    let page2_id = *document.get_pages().get(&2).unwrap();
    let page3_id = *document.get_pages().get(&3).unwrap();
    let root_id = document.root_id().unwrap();

    // Indirect /GoTo action targeting page 3.
    let goto_id = document.add_object(dictionary! {
        "Type" => "Action",
        "S" => "GoTo",
        "D" => vec![Object::Reference(page3_id), "Fit".into()],
    });
    document
        .get_dictionary_mut(root_id)
        .unwrap()
        .set("OpenAction", goto_id);
    assert_eq!(read_pdf_opening_page_index(&document).unwrap(), Some(2));

    // Verify the targeted reader loads indirect /OpenAction objects too.
    let indirect_path = temp_pdf_path("opening-page-indirect-goto");
    document.save(&indirect_path).unwrap();
    let (file, len) = open_source_file(&indirect_path).unwrap();
    let indexed = SourcePdf::open_catalog_projection(file, len, true).unwrap();
    assert_eq!(
        read_pdf_opening_page_index(&indexed.document).unwrap(),
        Some(2)
    );
    let _ = remove_file(indirect_path);

    // Named destination via /Names -> /Dests targeting page 2.
    let dests_tree = document.add_object(dictionary! {
        "Names" => vec![
            Object::string_literal("CoverPage"),
            Object::Array(vec![Object::Reference(page2_id), "Fit".into()]),
        ],
    });
    let names_dict = document.add_object(dictionary! { "Dests" => dests_tree });
    {
        let cat = document.get_dictionary_mut(root_id).unwrap();
        cat.set("Names", names_dict);
        cat.set("OpenAction", Object::string_literal("CoverPage"));
    }
    assert_eq!(read_pdf_opening_page_index(&document).unwrap(), Some(1));

    // Integer page index array (permissive form).
    document.get_dictionary_mut(root_id).unwrap().set(
        "OpenAction",
        Object::Array(vec![Object::Integer(2), "Fit".into()]),
    );
    assert_eq!(read_pdf_opening_page_index(&document).unwrap(), Some(2));

    // Non-GoTo /JavaScript action returns None.
    let js_action = document.add_object(dictionary! {
        "S" => "JavaScript",
        "JS" => Object::string_literal("app.alert('hi')"),
    });
    document
        .get_dictionary_mut(root_id)
        .unwrap()
        .set("OpenAction", js_action);
    assert_eq!(read_pdf_opening_page_index(&document).unwrap(), None);

    // Out-of-bounds opening page mutation is rejected.
    let err = set_opening_page(
        &mut document,
        &OpeningPageMutation {
            total_pages: 3,
            page_index: Some(3),
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("outside valid bounds"));
}

#[test]
fn renaming_a_bookmark_preserves_collapsed_counts_se_and_untouched_fields() {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_ids = (0..4)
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
            "Count" => 4,
        },
    );

    let struct_root_id = document.new_object_id();
    let se_part_a = document.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "Part",
        "P" => struct_root_id,
    });
    let se_sec_a1 = document.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "H1",
        "P" => se_part_a,
    });
    let se_sub_a1 = document.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "H2",
        "P" => se_sec_a1,
    });
    let se_part_b = document.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "Part",
        "P" => struct_root_id,
    });
    let se_leaf_b1 = document.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "H1",
        "P" => se_part_b,
    });
    let se_plain_leaf = document.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "Sect",
        "P" => struct_root_id,
    });
    document.set_object(
        struct_root_id,
        dictionary! {
            "Type" => "StructTreeRoot",
            "K" => vec![
                Object::Reference(se_part_a),
                Object::Reference(se_part_b),
                Object::Reference(se_plain_leaf),
            ],
        },
    );

    // Outline layout:
    // - Part A (open, Count=2, Dest=p0, /SE=se_part_a, /CustomTag=(keep-a))
    //   - Sec A1 (closed, Count=-1, /A GoTo p1, /SE=se_sec_a1)
    //     - Sub A1a (leaf, Dest=p2, /SE=se_sub_a1)
    //   - Sec A2 (leaf, Dest=p1)
    // - Part B (closed, Count=-1, no dest, /SE=se_part_b, /CustomNum=42)
    //   - Leaf B1 (leaf, Dest=p3, /SE=se_leaf_b1)
    // - Appendix (leaf, no dest, /SE=se_plain_leaf)
    // Root Outlines: visible = Part A (1+2) + Part B (1) + Appendix (1) = 5.
    let outlines_id = document.new_object_id();
    let part_a_id = document.new_object_id();
    let sec_a1_id = document.new_object_id();
    let sub_a1_id = document.new_object_id();
    let sec_a2_id = document.new_object_id();
    let part_b_id = document.new_object_id();
    let leaf_b1_id = document.new_object_id();
    let plain_leaf_id = document.new_object_id();

    let fit = |page_id| Object::Array(vec![Object::Reference(page_id), "Fit".into()]);
    document.set_object(
        sub_a1_id,
        dictionary! {
            "Title" => Object::string_literal("Sub A1a"),
            "Parent" => sec_a1_id,
            "Dest" => fit(page_ids[2]),
            "SE" => se_sub_a1,
        },
    );
    document.set_object(
        sec_a1_id,
        dictionary! {
            "Title" => Object::string_literal("Sec A1"),
            "Parent" => part_a_id,
            "Next" => sec_a2_id,
            "First" => sub_a1_id,
            "Last" => sub_a1_id,
            "Count" => -1,
            "A" => dictionary! { "S" => "GoTo", "D" => fit(page_ids[1]) },
            "SE" => se_sec_a1,
        },
    );
    document.set_object(
        sec_a2_id,
        dictionary! {
            "Title" => Object::string_literal("Sec A2"),
            "Parent" => part_a_id,
            "Prev" => sec_a1_id,
            "Dest" => fit(page_ids[1]),
        },
    );
    document.set_object(
        part_a_id,
        dictionary! {
            "Title" => Object::string_literal("Part A"),
            "Parent" => outlines_id,
            "Next" => part_b_id,
            "First" => sec_a1_id,
            "Last" => sec_a2_id,
            "Count" => 2,
            "Dest" => fit(page_ids[0]),
            "SE" => se_part_a,
            "CustomTag" => Object::string_literal("keep-a"),
        },
    );
    document.set_object(
        leaf_b1_id,
        dictionary! {
            "Title" => Object::string_literal("Leaf B1"),
            "Parent" => part_b_id,
            "Dest" => fit(page_ids[3]),
            "SE" => se_leaf_b1,
        },
    );
    document.set_object(
        part_b_id,
        dictionary! {
            "Title" => Object::string_literal("Part B"),
            "Parent" => outlines_id,
            "Prev" => part_a_id,
            "Next" => plain_leaf_id,
            "First" => leaf_b1_id,
            "Last" => leaf_b1_id,
            "Count" => -1,
            "SE" => se_part_b,
            "CustomNum" => 42,
        },
    );
    document.set_object(
        plain_leaf_id,
        dictionary! {
            "Title" => Object::string_literal("Appendix"),
            "Parent" => outlines_id,
            "Prev" => part_b_id,
            "SE" => se_plain_leaf,
        },
    );
    document.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => part_a_id,
            "Last" => plain_leaf_id,
            "Count" => 5,
            "RootExtra" => Object::Name(b"KeepRoot".to_vec()),
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => outlines_id,
        "StructTreeRoot" => struct_root_id,
    });
    document.trailer.set("Root", catalog_id);

    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();

    // Read outline, rename one bookmark in every category (destination-backed
    // closed branch, destination-less collapsed heading, destination-less leaf)
    // and insert one fresh bookmark to verify untouched fields never leak.
    let mut items = read_pdf_outline(&document, true).unwrap();
    items[0].items[0].title = "Sec A1 Renamed".to_string();
    items[1].title = "Part B Renamed".to_string();
    items[2].title = "Appendix Renamed".to_string();
    items.push(BookmarkEntry {
        title: "Brand New".to_string(),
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
    });
    let mutations = NativeMutationsFile {
        bookmarks: Some(BookmarksMutation {
            source: None,
            total_pages: 4,
            untitled_label: "Untitled".to_string(),
            items,
        }),
        ..NativeMutationsFile::default()
    };

    // Run both full-document mutation and targeted incremental append; both
    // must preserve collapsed counts, /SE references, and extra fields without
    // loading /StructTreeRoot during targeted incremental save.
    let mut full_doc = document.clone();
    apply_native_mutations(&mut full_doc, &mutations, "D:20261226100000Z").unwrap();

    let (_, targeted_base) = SourcePdf::open_mutation_append_base(
        original_bytes.as_slice(),
        original_bytes.len() as u64,
        &mutations,
    )
    .unwrap();
    assert!(
        !targeted_base
            .previous_document
            .objects
            .contains_key(&struct_root_id),
        "bookmark save must not load /StructTreeRoot"
    );
    assert!(
        !targeted_base
            .previous_document
            .objects
            .contains_key(&se_part_a),
        "bookmark save must not follow /SE targets"
    );

    let appended =
        append_native_mutations_to_bytes(&original_bytes, &mutations, "D:20261226100000Z").unwrap();
    let appended_doc = Document::load_mem(&appended.data).unwrap();

    for (label, doc) in [("full", &full_doc), ("incremental", &appended_doc)] {
        let outlines_ref = catalog(doc)
            .get(b"Outlines")
            .unwrap()
            .as_reference()
            .unwrap();
        let outlines = doc.get_dictionary(outlines_ref).unwrap();
        // Part A (1 + 2 visible) + Part B (1, closed) + Appendix (1) + Brand New (1) = 6.
        assert_eq!(
            outlines.get(b"Count").unwrap().as_i64().unwrap(),
            6,
            "{label}"
        );
        assert_eq!(
            outlines.get(b"RootExtra").unwrap().as_name().unwrap(),
            b"KeepRoot",
            "{label}"
        );

        let a_ref = outlines.get(b"First").unwrap().as_reference().unwrap();
        let a = doc.get_dictionary(a_ref).unwrap();
        assert_eq!(a.get(b"Count").unwrap().as_i64().unwrap(), 2, "{label}");
        assert_eq!(
            a.get(b"SE").unwrap().as_reference().unwrap(),
            se_part_a,
            "{label}"
        );
        assert_eq!(
            pdf_string_to_text(a.get(b"CustomTag").unwrap()).unwrap(),
            "keep-a",
            "{label}"
        );

        let a1_ref = a.get(b"First").unwrap().as_reference().unwrap();
        let a1 = doc.get_dictionary(a1_ref).unwrap();
        assert_eq!(
            pdf_string_to_text(a1.get(b"Title").unwrap()).unwrap(),
            "Sec A1 Renamed",
            "{label}"
        );
        assert_eq!(a1.get(b"Count").unwrap().as_i64().unwrap(), -1, "{label}");
        assert_eq!(
            a1.get(b"SE").unwrap().as_reference().unwrap(),
            se_sec_a1,
            "{label}"
        );

        let sub_ref = a1.get(b"First").unwrap().as_reference().unwrap();
        let sub = doc.get_dictionary(sub_ref).unwrap();
        assert_eq!(
            sub.get(b"SE").unwrap().as_reference().unwrap(),
            se_sub_a1,
            "{label}"
        );

        let b_ref = a.get(b"Next").unwrap().as_reference().unwrap();
        let b = doc.get_dictionary(b_ref).unwrap();
        assert_eq!(
            pdf_string_to_text(b.get(b"Title").unwrap()).unwrap(),
            "Part B Renamed",
            "{label}"
        );
        assert_eq!(b.get(b"Count").unwrap().as_i64().unwrap(), -1, "{label}");
        assert_eq!(
            b.get(b"SE").unwrap().as_reference().unwrap(),
            se_part_b,
            "{label}"
        );
        assert_eq!(
            b.get(b"CustomNum").unwrap().as_i64().unwrap(),
            42,
            "{label}"
        );

        let b1_ref = b.get(b"First").unwrap().as_reference().unwrap();
        let b1 = doc.get_dictionary(b1_ref).unwrap();
        assert_eq!(
            b1.get(b"SE").unwrap().as_reference().unwrap(),
            se_leaf_b1,
            "{label}"
        );

        let plain_ref = b.get(b"Next").unwrap().as_reference().unwrap();
        let plain = doc.get_dictionary(plain_ref).unwrap();
        assert_eq!(
            pdf_string_to_text(plain.get(b"Title").unwrap()).unwrap(),
            "Appendix Renamed",
            "{label}"
        );
        assert_eq!(
            plain.get(b"SE").unwrap().as_reference().unwrap(),
            se_plain_leaf,
            "{label}"
        );

        let brand_new_ref = plain.get(b"Next").unwrap().as_reference().unwrap();
        let brand_new = doc.get_dictionary(brand_new_ref).unwrap();
        assert!(
            brand_new.get(b"SE").is_err(),
            "{label}: new bookmark must not inherit /SE"
        );
    }
}

#[test]
fn reparenting_and_clearing_children_preserve_collapsed_state_and_se_without_leaking() {
    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let page_ids = (0..3)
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
            "Count" => 3,
        },
    );
    let se_chapter = document.add_object(dictionary! {"Type" => "StructElem", "S" => "H1"});
    let se_child = document.add_object(dictionary! {"Type" => "StructElem", "S" => "H2"});
    let se_deleted = document.add_object(dictionary! {"Type" => "StructElem", "S" => "Sect"});
    let se_emptied = document.add_object(dictionary! {"Type" => "StructElem", "S" => "Part"});

    let outlines_id = document.new_object_id();
    let chapter_id = document.new_object_id();
    let child_id = document.new_object_id();
    let deleted_id = document.new_object_id();
    let emptied_id = document.new_object_id();
    let emptied_child_id = document.new_object_id();

    let fit = |page_id| Object::Array(vec![Object::Reference(page_id), "Fit".into()]);
    document.set_object(
        child_id,
        dictionary! {
            "Title" => Object::string_literal("Child 1"),
            "Parent" => chapter_id,
            "Dest" => fit(page_ids[1]),
            "SE" => se_child,
        },
    );
    document.set_object(
        chapter_id,
        dictionary! {
            "Title" => Object::string_literal("Chapter 1"),
            "Parent" => outlines_id,
            "Next" => deleted_id,
            "First" => child_id,
            "Last" => child_id,
            "Count" => -1,
            "Dest" => fit(page_ids[0]),
            "SE" => se_chapter,
        },
    );
    document.set_object(
        deleted_id,
        dictionary! {
            "Title" => Object::string_literal("To Delete"),
            "Parent" => outlines_id,
            "Prev" => chapter_id,
            "Next" => emptied_id,
            "SE" => se_deleted,
        },
    );
    document.set_object(
        emptied_child_id,
        dictionary! {
            "Title" => Object::string_literal("Removed Child"),
            "Parent" => emptied_id,
            "Dest" => fit(page_ids[2]),
        },
    );
    document.set_object(
        emptied_id,
        dictionary! {
            "Title" => Object::string_literal("Emptied Branch"),
            "Parent" => outlines_id,
            "Prev" => deleted_id,
            "First" => emptied_child_id,
            "Last" => emptied_child_id,
            "Count" => -1,
            "Dest" => fit(page_ids[2]),
            "SE" => se_emptied,
        },
    );
    document.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => chapter_id,
            "Last" => emptied_id,
            "Count" => 3,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => outlines_id,
    });
    document.trailer.set("Root", catalog_id);

    let mut original_bytes = Vec::new();
    document.save_to(&mut original_bytes).unwrap();

    // Reparent collapsed Chapter 1 inside a new Folder (and rename its child),
    // delete "To Delete", clear all children of collapsed "Emptied Branch", and
    // append a new destination-less leaf at the end (must not inherit se_deleted).
    let existing = read_pdf_outline(&document, true).unwrap();
    let mut moved_chapter = existing[0].clone();
    moved_chapter.items[0].title = "Child 1 Renamed".to_string();
    let mut emptied = existing[2].clone();
    emptied.items.clear();
    let mutations = NativeMutationsFile {
        bookmarks: Some(BookmarksMutation {
            source: Some(BookmarkSourceMap {
                indices: vec![None, Some(0), Some(1), Some(3), None],
                ..Default::default()
            }),
            total_pages: 3,
            untitled_label: "Untitled".to_string(),
            items: vec![
                BookmarkEntry {
                    title: "New Folder".to_string(),
                    page_index: None,
                    page_y_ratio: None,
                    named_dest: None,
                    original_destination: None,
                    original_action: None,
                    original_named_dest: None,
                    bold: false,
                    italic: false,
                    color: None,
                    items: vec![moved_chapter],
                },
                emptied,
                BookmarkEntry {
                    title: "Unrelated Notes".to_string(),
                    page_index: None,
                    page_y_ratio: None,
                    named_dest: None,
                    original_destination: None,
                    original_action: None,
                    original_named_dest: None,
                    bold: false,
                    italic: false,
                    color: None,
                    items: Vec::new(),
                },
            ],
        }),
        ..NativeMutationsFile::default()
    };

    let appended =
        append_native_mutations_to_bytes(&original_bytes, &mutations, "D:20261226100100Z").unwrap();
    let doc = Document::load_mem(&appended.data).unwrap();
    let outlines_ref = catalog(&doc)
        .get(b"Outlines")
        .unwrap()
        .as_reference()
        .unwrap();
    let outlines = doc.get_dictionary(outlines_ref).unwrap();
    // New Folder (open, 1 + Chapter 1 closed = 2) + Emptied Branch (1) + Unrelated Notes (1) = 4.
    assert_eq!(outlines.get(b"Count").unwrap().as_i64().unwrap(), 4);

    let folder_ref = outlines.get(b"First").unwrap().as_reference().unwrap();
    let folder = doc.get_dictionary(folder_ref).unwrap();
    assert_eq!(folder.get(b"Count").unwrap().as_i64().unwrap(), 1);
    assert!(folder.get(b"SE").is_err());

    let ch_ref = folder.get(b"First").unwrap().as_reference().unwrap();
    let ch = doc.get_dictionary(ch_ref).unwrap();
    assert_eq!(ch.get(b"Count").unwrap().as_i64().unwrap(), -1);
    assert_eq!(ch.get(b"SE").unwrap().as_reference().unwrap(), se_chapter);

    let ch_child_ref = ch.get(b"First").unwrap().as_reference().unwrap();
    let ch_child = doc.get_dictionary(ch_child_ref).unwrap();
    assert_eq!(
        pdf_string_to_text(ch_child.get(b"Title").unwrap()).unwrap(),
        "Child 1 Renamed"
    );
    assert_eq!(
        ch_child.get(b"SE").unwrap().as_reference().unwrap(),
        se_child
    );

    let emp_ref = folder.get(b"Next").unwrap().as_reference().unwrap();
    let emp = doc.get_dictionary(emp_ref).unwrap();
    assert!(emp.get(b"First").is_err());
    assert!(emp.get(b"Last").is_err());
    assert!(emp.get(b"Count").is_err());
    assert_eq!(emp.get(b"SE").unwrap().as_reference().unwrap(), se_emptied);

    let notes_ref = emp.get(b"Next").unwrap().as_reference().unwrap();
    let notes = doc.get_dictionary(notes_ref).unwrap();
    assert!(
        notes.get(b"SE").is_err(),
        "deleted item's /SE must not leak onto a newly added destination-less item"
    );
}

#[test]
fn bookmark_continuation_stops_updating_ancestors_above_a_closed_branch() {
    let (mut document, page_id) = create_test_document();
    let outlines_id = document.new_object_id();
    let closed_part_id = document.new_object_id();
    let open_chapter_id = document.new_object_id();
    let existing_leaf_id = document.new_object_id();
    let fit = Object::Array(vec![Object::Reference(page_id), "Fit".into()]);

    document.set_object(
        existing_leaf_id,
        dictionary! {
            "Title" => Object::string_literal("Existing Leaf"),
            "Parent" => open_chapter_id,
            "Dest" => fit.clone(),
        },
    );
    document.set_object(
        open_chapter_id,
        dictionary! {
            "Title" => Object::string_literal("Open Chapter"),
            "Parent" => closed_part_id,
            "First" => existing_leaf_id,
            "Last" => existing_leaf_id,
            "Count" => 1,
            "Dest" => fit.clone(),
        },
    );
    // Closed Part has 1 open child with 1 leaf -> Count = -2, contributing 1 to root.
    document.set_object(
        closed_part_id,
        dictionary! {
            "Title" => Object::string_literal("Closed Part"),
            "Parent" => outlines_id,
            "First" => open_chapter_id,
            "Last" => open_chapter_id,
            "Count" => -2,
            "Dest" => fit,
        },
    );
    document.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => closed_part_id,
            "Last" => closed_part_id,
            "Count" => 1,
        },
    );
    let root_id = document.root_id().unwrap();
    document
        .get_dictionary_mut(root_id)
        .unwrap()
        .set("Outlines", outlines_id);

    let entry = |title: &str| BookmarkEntry {
        title: title.to_string(),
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
    };

    // Append 2 leaves under Open Chapter ([0, 0]): Open Chapter becomes 3,
    // Closed Part becomes -4, Root Outlines stays 1!
    set_bookmarks(
        &mut document,
        &BookmarksMutation {
            source: None,
            total_pages: 1,
            untitled_label: "Untitled".to_string(),
            items: vec![entry("Added 1"), entry("Added 2")],
        },
        Some(&NativeMutationContinuation {
            family: NativeMutationContinuationFamily::Bookmarks,
            chunk_index: 1,
            chunk_count: 2,
            bookmark_path: vec![0, 0],
        }),
    )
    .unwrap();

    assert_eq!(
        document
            .get_dictionary(open_chapter_id)
            .unwrap()
            .get(b"Count")
            .unwrap()
            .as_i64()
            .unwrap(),
        3
    );
    assert_eq!(
        document
            .get_dictionary(closed_part_id)
            .unwrap()
            .get(b"Count")
            .unwrap()
            .as_i64()
            .unwrap(),
        -4
    );
    assert_eq!(
        document
            .get_dictionary(outlines_id)
            .unwrap()
            .get(b"Count")
            .unwrap()
            .as_i64()
            .unwrap(),
        1
    );

    // Append 1 item directly under Closed Part ([0]): Closed Part becomes -5,
    // Root Outlines stays 1!
    set_bookmarks(
        &mut document,
        &BookmarksMutation {
            source: None,
            total_pages: 1,
            untitled_label: "Untitled".to_string(),
            items: vec![entry("Sibling Chapter")],
        },
        Some(&NativeMutationContinuation {
            family: NativeMutationContinuationFamily::Bookmarks,
            chunk_index: 2,
            chunk_count: 3,
            bookmark_path: vec![0],
        }),
    )
    .unwrap();

    assert_eq!(
        document
            .get_dictionary(closed_part_id)
            .unwrap()
            .get(b"Count")
            .unwrap()
            .as_i64()
            .unwrap(),
        -5
    );
    assert_eq!(
        document
            .get_dictionary(outlines_id)
            .unwrap()
            .get(b"Count")
            .unwrap()
            .as_i64()
            .unwrap(),
        1
    );
}

#[test]
fn bookmark_save_preserves_root_metadata_and_otherwise_matches_plain_replacement() {
    let (mut document, page_id) = create_test_document();
    let fit = Object::Array(vec![Object::Reference(page_id), "Fit".into()]);
    let outlines_id = document.new_object_id();
    let parent_id = document.new_object_id();
    let child_id = document.new_object_id();
    document.set_object(
        child_id,
        dictionary! {
            "Title" => Object::string_literal("Child"),
            "Parent" => parent_id,
            "Dest" => fit.clone(),
        },
    );
    document.set_object(
        parent_id,
        dictionary! {
            "Title" => Object::string_literal("Parent"),
            "Parent" => outlines_id,
            "First" => child_id,
            "Last" => child_id,
            "Count" => 1,
            "Dest" => fit,
        },
    );
    document.set_object(
        outlines_id,
        dictionary! {
            "Type" => "Outlines",
            "First" => parent_id,
            "Last" => parent_id,
            "Count" => 2,
            "CustomRoot" => 42,
        },
    );
    let root_id = document.root_id().unwrap();
    document
        .get_dictionary_mut(root_id)
        .unwrap()
        .set("Outlines", outlines_id);

    let mut items = read_pdf_outline(&document, true).unwrap();
    items[0].title = "Parent Renamed".to_string();
    let mutations = NativeMutationsFile {
        bookmarks: Some(BookmarksMutation {
            source: None,
            total_pages: 1,
            untitled_label: "Untitled".to_string(),
            items,
        }),
        ..NativeMutationsFile::default()
    };

    // Apart from the preserved root extension, the open tree must match a plain replacement.
    let mut with_existing = document.clone();
    set_bookmarks(
        &mut with_existing,
        mutations.bookmarks.as_ref().unwrap(),
        None,
    )
    .unwrap();
    let mut without_existing = document;
    without_existing
        .get_dictionary_mut(root_id)
        .unwrap()
        .remove(b"Outlines");
    set_bookmarks(
        &mut without_existing,
        mutations.bookmarks.as_ref().unwrap(),
        None,
    )
    .unwrap();

    let saved_root = with_existing
        .catalog()
        .unwrap()
        .get(b"Outlines")
        .unwrap()
        .as_reference()
        .unwrap();
    assert_eq!(
        with_existing
            .get_dictionary_mut(saved_root)
            .unwrap()
            .remove(b"CustomRoot"),
        Some(Object::Integer(42))
    );
    let mut bytes_with = Vec::new();
    with_existing.save_to(&mut bytes_with).unwrap();
    let mut bytes_without = Vec::new();
    without_existing.save_to(&mut bytes_without).unwrap();
    assert_eq!(bytes_with, bytes_without);
}

fn outline_edit(items: serde_json::Value, source: serde_json::Value) -> NativeMutationsFile {
    serde_json::from_value(serde_json::json!({
        "bookmarks": {"totalPages": 2, "untitledLabel": "Untitled", "items": items, "source": source}
    })).unwrap()
}

fn outline_root(doc: &Document) -> ObjectId {
    catalog(doc)
        .get(b"Outlines")
        .unwrap()
        .as_reference()
        .unwrap()
}

#[test]
fn outline_identity_rename_preserves_duplicate_headings_and_their_children() {
    let mut doc = create_opening_page_test_document(2);
    let mut items = serde_json::json!([
        {"title":"Part","items":[{"title":"Introduction","pageIndex":0,"items":[]}]},
        {"title":"Part","items":[{"title":"Introduction","pageIndex":1,"items":[]}]}
    ]);
    let date = "D:20261226100000Z";
    apply_native_mutations(
        &mut doc,
        &outline_edit(items.clone(), serde_json::Value::Null),
        date,
    )
    .unwrap();
    let root = outline_root(&doc);
    let tags: Vec<_> = (0..4)
        .map(|_| doc.add_object(dictionary! {"Type"=>"StructElem"}))
        .collect();
    for i in 0..2 {
        let parent = outline_level_item_at(&doc, root, i).unwrap();
        let child = outline_level_item_at(&doc, parent, 0).unwrap();
        let heading = doc.get_dictionary_mut(parent).unwrap();
        heading.set("Count", if i == 0 { -1 } else { 1 });
        heading.set("SE", tags[i as usize * 2]);
        doc.get_dictionary_mut(child)
            .unwrap()
            .set("SE", tags[i as usize * 2 + 1]);
    }
    doc.get_dictionary_mut(root).unwrap().set("Count", 3);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    items[0]["title"] = "Part I".into();
    let edit = outline_edit(items, serde_json::json!({"indices":[0,1,2,3]}));
    apply_native_mutations(&mut doc, &edit, date).unwrap();
    let appended = append_native_mutations_to_bytes(&bytes, &edit, date).unwrap();
    for saved in [doc, Document::load_mem(&appended.data).unwrap()] {
        for i in 0..2 {
            let parent = outline_level_item_at(&saved, outline_root(&saved), i).unwrap();
            let child = outline_level_item_at(&saved, parent, 0).unwrap();
            let heading = saved.get_dictionary(parent).unwrap();
            assert_eq!(
                heading.get(b"Count").unwrap().as_i64().unwrap(),
                if i == 0 { -1 } else { 1 }
            );
            for (offset, id) in [parent, child].into_iter().enumerate() {
                assert_eq!(
                    saved
                        .get_dictionary(id)
                        .unwrap()
                        .get(b"SE")
                        .unwrap()
                        .as_reference()
                        .unwrap(),
                    tags[i as usize * 2 + offset]
                );
            }
        }
    }
}

#[test]
fn outline_identity_replacements_do_not_inherit_deleted_links() {
    let mut doc = create_opening_page_test_document(2);
    let date = "D:20261226100000Z";
    let items = serde_json::json!([{"title":"Index","pageIndex":0,"items":[]}]);
    apply_native_mutations(
        &mut doc,
        &outline_edit(items, serde_json::Value::Null),
        date,
    )
    .unwrap();
    let old = outline_level_item_at(&doc, outline_root(&doc), 0).unwrap();
    let tag = doc.add_object(dictionary! {"Type"=>"StructElem"});
    doc.get_dictionary_mut(old).unwrap().set("SE", tag);
    for (title, page) in [("Index", 1), ("New", 0)] {
        let mut saved = doc.clone();
        let replacement = serde_json::json!([{"title":title,"pageIndex":page,"items":[]}]);
        apply_native_mutations(
            &mut saved,
            &outline_edit(replacement, serde_json::json!({"indices":[null]})),
            date,
        )
        .unwrap();
        let id = outline_level_item_at(&saved, outline_root(&saved), 0).unwrap();
        assert!(saved.get_dictionary(id).unwrap().get(b"SE").is_err());
    }
}

#[test]
fn outline_identity_later_batches_keep_a_closed_shell_and_tagged_children() {
    let mut doc = create_opening_page_test_document(2);
    let date = "D:20261226100000Z";
    let leaf = serde_json::json!({"title":"Leaf","pageIndex":0,"items":[]});
    let parent = serde_json::json!({"title":"Part","items":[leaf.clone()]});
    apply_native_mutations(
        &mut doc,
        &outline_edit(serde_json::json!([parent]), serde_json::Value::Null),
        date,
    )
    .unwrap();
    // Build a source tree larger than one admitted request without asking
    // the mutation parser to accept an oversized batch.
    let mut original = read_pdf_outline(&doc, true).unwrap();
    let prefix = outline_edit(serde_json::json!([leaf.clone()]), serde_json::Value::Null);
    let mut roots = vec![prefix.bookmarks.unwrap().items.remove(0); 5000];
    roots.append(&mut original);
    set_bookmarks(
        &mut doc,
        &BookmarksMutation {
            total_pages: 2,
            untitled_label: "Untitled".into(),
            source: None,
            items: roots,
        },
        None,
    )
    .unwrap();
    let root = outline_root(&doc);
    let heading = outline_level_item_at(&doc, root, 5000).unwrap();
    let child = outline_level_item_at(&doc, heading, 0).unwrap();
    let h_tag = doc.add_object(dictionary! {"Type"=>"StructElem"});
    let c_tag = doc.add_object(dictionary! {"Type"=>"StructElem"});
    doc.get_dictionary_mut(heading).unwrap().set("SE", h_tag);
    doc.get_dictionary_mut(heading).unwrap().set("Count", -1);
    doc.get_dictionary_mut(child).unwrap().set("SE", c_tag);
    doc.get_dictionary_mut(root).unwrap().set("Count", 5001);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let mut prefix = vec![leaf.clone(); 5000];
    prefix[0]["title"] = "Renamed leaf".into();
    let first = outline_edit(
        serde_json::Value::Array(prefix),
        serde_json::json!({"indices":(0..5000).collect::<Vec<_>>(),"more":true}),
    );
    let mut shell = outline_edit(
        serde_json::json!([{"title":"Renamed","items":[]}]),
        serde_json::json!({"indices":[5000],"more":true}),
    );
    let mut children = outline_edit(
        serde_json::json!([leaf]),
        serde_json::json!({"indices":[5001],"parent":5000}),
    );
    for (index, edit, path) in [(1, &mut shell, vec![]), (2, &mut children, vec![5000])] {
        edit.continuation = Some(NativeMutationContinuation {
            family: NativeMutationContinuationFamily::Bookmarks,
            chunk_index: index,
            chunk_count: 3,
            bookmark_path: path,
        });
    }
    for edit in [first, shell, children] {
        bytes = append_native_mutations_to_bytes(&bytes, &edit, date)
            .unwrap()
            .data;
    }
    let saved = Document::load_mem(&bytes).unwrap();
    let root = outline_root(&saved);
    let heading = outline_level_item_at(&saved, root, 5000).unwrap();
    let child = outline_level_item_at(&saved, heading, 0).unwrap();
    assert_eq!(
        saved
            .get_dictionary(heading)
            .unwrap()
            .get(b"Count")
            .unwrap()
            .as_i64()
            .unwrap(),
        -1
    );
    assert_eq!(
        saved
            .get_dictionary(root)
            .unwrap()
            .get(b"Count")
            .unwrap()
            .as_i64()
            .unwrap(),
        5001
    );
    assert!(saved
        .get_dictionary(root)
        .unwrap()
        .get(b"EVBOutlineSource")
        .is_err());
    for (id, tag) in [(heading, h_tag), (child, c_tag)] {
        assert_eq!(
            saved
                .get_dictionary(id)
                .unwrap()
                .get(b"SE")
                .unwrap()
                .as_reference()
                .unwrap(),
            tag
        );
    }
}
#[test]
fn undo_after_save_restores_closed_tagged_heading_and_child() {
    let date = "D:20261226100000Z";
    let mut doc = create_opening_page_test_document(2);
    let child = serde_json::json!({"title":"Child","pageIndex":1,"items":[]});
    let parent = serde_json::json!({"title":"Part","items":[child.clone()]});
    let original = serde_json::json!([parent]);
    apply_native_mutations(
        &mut doc,
        &outline_edit(original.clone(), serde_json::Value::Null),
        date,
    )
    .unwrap();
    let root = outline_root(&doc);
    let heading = outline_level_item_at(&doc, root, 0).unwrap();
    let leaf = outline_level_item_at(&doc, heading, 0).unwrap();
    let tag = doc.add_object(dictionary! {"Type"=>"StructElem"});
    let child_tag = doc.add_object(dictionary! {"Type"=>"StructElem"});
    doc.get_dictionary_mut(root).unwrap().set("Count", 1);
    doc.get_dictionary_mut(heading).unwrap().set("Count", -1);
    doc.get_dictionary_mut(heading).unwrap().set("SE", tag);
    doc.get_dictionary_mut(leaf).unwrap().set("SE", child_tag);
    let mut initial = Vec::new();
    doc.save_to(&mut initial).unwrap();
    let restore = outline_edit(original, serde_json::json!({"root":root,"indices":[0,1]}));
    for first in [
        outline_edit(serde_json::json!([]), serde_json::json!({"indices":[]})),
        outline_edit(
            serde_json::json!([{"title":"Part","items":[]},child]),
            serde_json::json!({"indices":[0,1]}),
        ),
    ] {
        for incremental in [false, true] {
            let mut bytes = initial.clone();
            for edit in [&first, &restore] {
                if incremental {
                    bytes = append_native_mutations_to_bytes(&bytes, edit, date)
                        .unwrap()
                        .data;
                } else {
                    let mut full = Document::load_mem(&bytes).unwrap();
                    apply_native_mutations(&mut full, edit, date).unwrap();
                    bytes.clear();
                    full.save_to(&mut bytes).unwrap();
                }
            }
            let saved = Document::load_mem(&bytes).unwrap();
            let parent = outline_level_item_at(&saved, outline_root(&saved), 0).unwrap();
            let kid = outline_level_item_at(&saved, parent, 0).unwrap();
            assert_eq!(
                saved
                    .get_dictionary(parent)
                    .unwrap()
                    .get(b"Count")
                    .unwrap()
                    .as_i64()
                    .unwrap(),
                -1
            );
            for (id, expected) in [(parent, tag), (kid, child_tag)] {
                assert_eq!(
                    saved
                        .get_dictionary(id)
                        .unwrap()
                        .get(b"SE")
                        .unwrap()
                        .as_reference()
                        .unwrap(),
                    expected
                );
            }
        }
    }
}

#[test]
fn moved_bookmark_with_first_child_writes_fit_in_both_save_modes() {
    let date = "D:20261226100000Z";
    let mut doc = create_opening_page_test_document(2);
    let page = doc.get_pages()[&1];
    let mut part = serde_json::json!({"title":"Part","pageIndex":0,"items":[],
        "originalDestination":{"sourceTarget":{"num":page.0,"gen":page.1},"kind":"Fit","coordinates":[]}});
    apply_native_mutations(
        &mut doc,
        &outline_edit(serde_json::json!([part]), serde_json::Value::Null),
        date,
    )
    .unwrap();
    let root = outline_root(&doc);
    let mut input = Vec::new();
    doc.save_to(&mut input).unwrap();
    part["items"] = serde_json::json!([{"title":"Intro","pageIndex":1,"items":[]}]);
    let edit = outline_edit(
        serde_json::json!([{"title":"Preface","pageIndex":0,"items":[]},part]),
        serde_json::json!({"root":root,"indices":[null,0,null]}),
    );
    for incremental in [false, true] {
        let bytes = if incremental {
            append_native_mutations_to_bytes(&input, &edit, date)
                .unwrap()
                .data
        } else {
            let mut full = Document::load_mem(&input).unwrap();
            apply_native_mutations(&mut full, &edit, date).unwrap();
            let mut bytes = Vec::new();
            full.save_to(&mut bytes).unwrap();
            bytes
        };
        let saved = Document::load_mem(&bytes).unwrap();
        let moved = outline_level_item_at(&saved, outline_root(&saved), 1).unwrap();
        let dest = saved
            .get_dictionary(moved)
            .unwrap()
            .get(b"Dest")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(dest[0].as_reference().unwrap(), page);
        assert_eq!(dest[1].as_name().unwrap(), b"Fit");
        assert!(outline_level_item_at(&saved, moved, 0).is_ok());
    }
}
