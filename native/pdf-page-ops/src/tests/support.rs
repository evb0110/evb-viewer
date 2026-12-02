    fn create_test_document() -> (Document, ObjectId) {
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
        (document, page_id)
    }

    /// Small metadata fixture shared by page-operation regression tests.
    fn create_outline_fixture() -> (Document, ObjectId) {
        let (mut document, page_id) = create_test_document();
        set_page_labels(
            &mut document,
            &PageLabelsMutation {
                total_pages: 1,
                ranges: vec![PageLabelRange {
                    start_page: 1,
                    style: Some("r".to_string()),
                    prefix: "intro-".to_string(),
                    start_number: 1,
                }],
            },
            false,
        )
        .unwrap();
        set_bookmarks(
            &mut document,
            &BookmarksMutation {
                total_pages: 1,
                untitled_label: "Untitled".to_string(),
                items: vec![BookmarkEntry {
                    title: "Parent".to_string(),
                    page_index: Some(0),
                    page_y_ratio: None,
                    named_dest: None,
                    original_destination: None,
                    original_action: None,
                    original_named_dest: None,
                    bold: false,
                    italic: false,
                    color: None,
                    items: vec![BookmarkEntry {
                        title: "Child".to_string(),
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
                }],
            },
            None,
        )
        .unwrap();
        (document, page_id)
    }

    fn crop_box(document: &Document, page_id: ObjectId) -> Vec<f64> {
        document
            .get_dictionary(page_id)
            .unwrap()
            .get(b"CropBox")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_float().unwrap() as f64)
            .collect()
    }

    fn string_bytes(document: &Document, object_id: ObjectId, key: &[u8]) -> Vec<u8> {
        document
            .get_dictionary(object_id)
            .unwrap()
            .get(key)
            .unwrap()
            .as_str()
            .unwrap()
            .to_vec()
    }

    fn catalog(document: &Document) -> &Dictionary {
        document
            .get_dictionary(document.root_id().unwrap())
            .unwrap()
    }

    fn temp_pdf_path(label: &str) -> PathBuf {
        // Wall-clock timestamps can repeat when tests request paths in parallel.
        static NEXT_PATH_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT_PATH_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let process_id = std::process::id();
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("evb-pdf-page-ops-{label}-{process_id}-{unique}-{sequence}.pdf"))
    }

    #[test]
    fn temporary_pdf_paths_are_unique_across_parallel_callers() {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        let workers: Vec<_> = (0..16)
            .map(|_| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    (0..4096)
                        .map(|_| temp_pdf_path("parallel-recovery"))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut paths = std::collections::HashSet::new();
        for worker in workers {
            for path in worker.join().unwrap() {
                assert!(paths.insert(path.clone()), "duplicate temporary PDF path: {path:?}");
            }
        }
    }

    fn create_test_note_pdf() -> (Document, ObjectId, ObjectId) {
        let (mut document, page_id) = create_test_document();
        let popup_id = document.add_object(dictionary! {
            "Subtype" => "Popup",
            "Contents" => Object::string_literal("old popup"),
        });
        let target_id = document.add_object(dictionary! {
            "Subtype" => "FreeText",
            "Contents" => Object::string_literal("old target"),
            "Popup" => popup_id,
        });
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(target_id)]);

        (document, target_id, popup_id)
    }

    fn assert_approximately(left: f64, right: f64) {
        assert!(
            (left - right).abs() < 0.01,
            "expected {left} to be approximately {right}"
        );
    }

    fn rectangle_shape(stable_key: &str, color: &str) -> ShapeAnnotation {
        ShapeAnnotation {
            author: None,
            shape_type: "rectangle".to_string(),
            page_index: 0,
            x: 0.1,
            y: 0.2,
            width: 0.3,
            height: 0.2,
            x2: None,
            y2: None,
            color: color.to_string(),
            fill_color: Some("#abcdef".to_string()),
            opacity: 0.5,
            stroke_width: 3.0,
            points: Vec::new(),
            strokes: Vec::new(),
            annotation_id: None,
            stable_key: Some(stable_key.to_string()),
            pdf_subtype: None,
            line_start_style: None,
            line_end_style: None,
            created_at: Some(1_780_000_000_000),
            modified_at: Some(1_780_000_060_000),
        }
    }

    fn ink_shape(stable_key: &str, color: &str) -> ShapeAnnotation {
        let points = vec![
            ShapePoint {x: 0.1, y: 0.7},
            ShapePoint {x: 0.2, y: 0.65},
            ShapePoint {x: 0.3, y: 0.72},
        ];
        ShapeAnnotation {
            author: None,
            shape_type: "polyline".to_string(),
            page_index: 0,
            x: 0.1,
            y: 0.65,
            width: 0.2,
            height: 0.07,
            x2: None,
            y2: None,
            color: color.to_string(),
            fill_color: None,
            opacity: 0.65,
            stroke_width: 2.5,
            points: points.clone(),
            strokes: vec![points],
            annotation_id: None,
            stable_key: Some(stable_key.to_string()),
            pdf_subtype: Some("Ink".to_string()),
            line_start_style: None,
            line_end_style: None,
            created_at: Some(1_780_000_000_000),
            modified_at: Some(1_780_000_060_000),
        }
    }

    fn create_test_markup_pdf(subtype: &str) -> (Document, ObjectId, ObjectId) {
        let (mut document, page_id) = create_test_document();
        let annot_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => subtype,
            "Rect" => vec![20.into(), 20.into(), 100.into(), 50.into()],
            "C" => vec![1.into(), 1.into(), 0.into()],
        });
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", vec![Object::Reference(annot_id)]);
        (document, page_id, annot_id)
    }

/// The synthesized appearance of the first flattened annotation, or `None`
/// when print layout drew nothing for it.
fn print_annotation_appearance(document: &Document) -> Option<Vec<u8>> {
    let page_id = *document.get_pages().values().next().unwrap();
    let resources = document.get_dictionary(page_id).unwrap().get(b"Resources").unwrap();
    let form_id = resources.as_dict().unwrap().get(b"XObject").unwrap().as_dict().unwrap().get(b"P0").unwrap().as_reference().unwrap();
    let form = document.get_object(form_id).unwrap().as_stream().unwrap();
    let names = form.dict.get(b"Resources").unwrap().as_dict().unwrap().get(b"XObject").ok()?;
    let appearance_id = names.as_dict().unwrap().get(b"PrintAnnot0").ok()?.as_reference().unwrap();
    Some(document.get_object(appearance_id).unwrap().as_stream().unwrap().decompressed_content().unwrap())
}

    /// Each page's label as a reader shows it, from the document's label tree.
    fn page_label_texts(document: &Document) -> Vec<String> {
        fn roman(mut number: u32) -> String {
            let mut text = String::new();
            for (value, digits) in [
                (1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"),
                (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i"),
            ] {
                while number >= value {
                    number -= value;
                    text.push_str(digits);
                }
            }
            text
        }
        let alpha = |number: u32, base: u8| {
            char::from(base + ((number - 1) % 26) as u8)
                .to_string()
                .repeat((number as usize - 1) / 26 + 1)
        };
        let pages = document.get_pages().len() as u32;
        let mut ranges = match document.catalog().unwrap().get(b"PageLabels") {
            Ok(tree) => read_page_label_ranges(document, tree, pages).unwrap(),
            Err(_) => Vec::new(),
        };
        add_implicit_default_page_label_range(&mut ranges, pages);
        (0..pages)
            .map(|index| {
                let range = ranges.iter().rev().find(|range| range.page_index <= index).unwrap();
                let number = range.start.unwrap_or(1) + index - range.page_index;
                let numeral = match range.style.as_deref() {
                    None => String::new(),
                    Some("R") => roman(number).to_uppercase(),
                    Some("r") => roman(number),
                    Some("A") => alpha(number, b'A'),
                    Some("a") => alpha(number, b'a'),
                    Some(_) => number.to_string(),
                };
                format!("{}{numeral}", range.prefix.clone().unwrap_or_default())
            })
            .collect()
    }

    /// The `/Nums` keys of a document's label tree: where its ranges start.
    fn page_label_starts(document: &Document) -> Vec<u32> {
        let pages = document.get_pages().len() as u32;
        let tree = document.catalog().unwrap().get(b"PageLabels").unwrap();
        read_page_label_ranges(document, tree, pages)
            .unwrap()
            .iter()
            .map(|range| range.page_index)
            .collect()
    }

    /// A page-structure edit of PDFs in memory, written and verified as the
    /// engine writes a file.
    fn page_structure_bytes(edit: PageStructureEdit, inputs: &[&[u8]]) -> Result<PageMutationBytes> {
        let sources = inputs
            .iter()
            .map(|data| SourcePdf::open(*data, data.len() as u64))
            .collect::<Result<Vec<_>>>()?;
        let subset = edit_page_structure(edit, &sources)?;
        let data = subset.write(&sources, Vec::new())?;
        subset.verify(&sources, &data.as_slice(), data.len() as u64)?;
        Ok(PageMutationBytes {
            data,
            page_count: subset.page_count,
        })
    }

    fn delete_browser_pdf_pages(data: &[u8], pages: &[u32]) -> Result<PageMutationBytes> {
        page_structure_bytes(PageStructureEdit::Delete(pages), &[data])
    }

    fn extract_browser_pdf_pages(data: &[u8], pages: &[u32]) -> Result<PageMutationBytes> {
        page_structure_bytes(PageStructureEdit::Extract(pages), &[data])
    }

    fn reorder_browser_pdf_pages(data: &[u8], pages: &[u32]) -> Result<PageMutationBytes> {
        page_structure_bytes(PageStructureEdit::Reorder(pages), &[data])
    }

    fn insert_browser_pdf_pages(
        data: &[u8],
        insertion_data: &[u8],
        after_page: u32,
    ) -> Result<PageMutationBytes> {
        page_structure_bytes(PageStructureEdit::Insert { after_page }, &[data, insertion_data])
    }
