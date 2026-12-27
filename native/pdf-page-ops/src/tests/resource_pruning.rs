/// A PDF whose pages share one resource dictionary, as many scanners and
/// generators write it.
struct SharedResources {
    document: Document,
    resources: ObjectId,
    pages: ObjectId,
    kids: Vec<ObjectId>,
}

impl SharedResources {
    fn new() -> Self {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let resources = document.add_object(dictionary! {});
        Self {
            document,
            resources,
            pages,
            kids: Vec::new(),
        }
    }

    fn name(&mut self, category: &str, name: &str, value: impl Into<Object>) {
        let resources = self.document.get_dictionary_mut(self.resources).unwrap();
        if !resources.has(category.as_bytes()) {
            resources.set(category, dictionary! {});
        }
        resources
            .get_mut(category.as_bytes())
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set(name, value.into());
    }

    fn picture(&mut self, marker: &str) -> ObjectId {
        self.document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 8, "Height" => 1,
                "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            },
            marker.as_bytes().to_vec(),
        ))
    }

    fn form(&mut self, resources: Option<Dictionary>, content: &str) -> ObjectId {
        let mut form = dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 9.into(), 9.into()],
        };
        if let Some(resources) = resources {
            form.set("Resources", resources);
        }
        self.document
            .add_object(Stream::new(form, content.as_bytes().to_vec()))
    }

    fn page(&mut self, content: Stream) -> ObjectId {
        let content = self.document.add_object(content);
        let page = self.document.add_object(dictionary! {
            "Type" => "Page", "Parent" => self.pages, "Contents" => content,
            "Resources" => self.resources,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        });
        self.kids.push(page);
        page
    }

    fn save(mut self) -> Vec<u8> {
        self.document.set_object(
            self.pages,
            dictionary! {
                "Type" => "Pages", "Count" => self.kids.len() as i64,
                "Kids" => self.kids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            },
        );
        let catalog = self
            .document
            .add_object(dictionary! { "Type" => "Catalog", "Pages" => self.pages });
        self.document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        self.document.save_to(&mut bytes).unwrap();
        bytes
    }
}

fn drawing(content: &str) -> Stream {
    Stream::new(dictionary! {}, content.as_bytes().to_vec())
}

fn holds(pdf: &[u8], marker: &str) -> bool {
    let mut document = Document::load_mem(pdf).unwrap();
    let mut unpacked = Vec::new();
    document.save_to(&mut unpacked).unwrap();
    unpacked
        .windows(marker.len())
        .any(|window| window == marker.as_bytes())
}

/// Three pages with a picture and a font each, all named in one dictionary.
fn three_pages_with_shared_resources() -> Vec<u8> {
    let mut pdf = SharedResources::new();
    for number in 1..=3 {
        let picture = pdf.picture(&format!("PICTURE{number}"));
        pdf.name("XObject", &format!("Im{number}"), picture);
        let program = pdf.document.add_object(Stream::new(
            dictionary! {},
            format!("PROGRAM{number}").into(),
        ));
        let descriptor = pdf.document.add_object(dictionary! {
            "Type" => "FontDescriptor", "FontName" => format!("Face{number}").as_str(),
            "FontFile2" => program,
        });
        let font = pdf.document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "TrueType", "FontDescriptor" => descriptor,
            "BaseFont" => format!("Face{number}").as_str(),
        });
        pdf.name("Font", &format!("F{number}"), font);
        pdf.name(
            "Properties",
            &format!("MC{number}"),
            dictionary! { "ActualText" => Object::string_literal(format!("WORDS{number}")) },
        );
        pdf.page(drawing(&format!(
            "q 8 0 0 8 0 0 cm /Im{number} Do Q /Span /MC{number} BDC BT /F{number} 9 Tf (a) Tj ET EMC"
        )));
    }
    pdf.save()
}

fn assert_only_page_two_remains(pdf: &[u8]) {
    assert_eq!(Document::load_mem(pdf).unwrap().get_pages().len(), 1);
    for (kind, kept) in [("PICTURE", 2), ("PROGRAM", 2), ("WORDS", 2)] {
        for number in 1..=3 {
            assert_eq!(
                holds(pdf, &format!("{kind}{number}")),
                number == kept,
                "{kind}{number}"
            );
        }
    }
}

#[test]
fn page_edits_leave_the_pictures_and_fonts_of_removed_pages_behind() {
    let input = three_pages_with_shared_resources();
    assert_only_page_two_remains(&extract_browser_pdf_pages(&input, &[2]).unwrap().data);
    assert_only_page_two_remains(&delete_browser_pdf_pages(&input, &[1, 3]).unwrap().data);
    let split = ws09_split_instructions(&[(1, 100.0, 100.0)]);
    assert_only_page_two_remains(&split_pages_bytes(&input, &split).unwrap().data);

    let reordered = reorder_browser_pdf_pages(&input, &[3, 1, 2]).unwrap().data;
    assert!((1..=3).all(|number| holds(&reordered, &format!("PICTURE{number}"))));
}

#[test]
fn page_edits_distinguish_a_stamp_state_and_an_image_named_p_from_a_page_link() {
    let mut pdf = SharedResources::new();
    let visible = pdf.picture("KEPTMARK");
    let discarded = pdf.picture("DISCARD!");
    pdf.name("XObject", "Visible", visible);
    pdf.name("XObject", "P", discarded);
    // Separate dictionaries both list the two images.
    let first = pdf.page(drawing("/P Do"));
    pdf.document.get_dictionary_mut(first).unwrap().set(
        "Resources",
        dictionary! { "XObject" => dictionary! { "Visible" => visible, "P" => discarded } },
    );
    let second = pdf.page(drawing(""));
    let appearance = pdf.document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "Resources" => pdf.resources,
            "BBox" => vec![0.into(), 0.into(), 9.into(), 9.into()],
        },
        b"/Visible Do".to_vec(),
    ));
    let stamp = pdf.document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Stamp", "P" => second,
        "Rect" => vec![0.into(), 0.into(), 9.into(), 9.into()],
        "AP" => dictionary! { "N" => dictionary! { "P" => appearance } }, "AS" => "P",
    });
    pdf.document
        .get_dictionary_mut(second)
        .unwrap()
        .set("Annots", vec![Object::Reference(stamp)]);
    let input = pdf.save();
    let split = ws09_split_instructions(&[(1, 100.0, 100.0)]);
    for output in [
        extract_browser_pdf_pages(&input, &[2]).unwrap().data,
        split_pages_bytes(&input, &split).unwrap().data,
    ] {
        assert!(holds(&output, "KEPTMARK"));
        assert!(!holds(&output, "DISCARD!"));
    }
}

#[test]
fn page_edits_keep_what_kept_pages_draw_through_forms_patterns_fonts_and_appearances() {
    let mut pdf = SharedResources::new();
    // Each picture is named by the shared dictionary only, and each holder
    // reaches it another way.
    for marker in [
        "BYFORM", "BYNESTED", "BYTILES", "BYGLYPH", "BYMASK", "BYSTAMP", "BYNOBODY",
    ] {
        let picture = pdf.picture(marker);
        pdf.name("XObject", marker, picture);
    }
    let form = pdf.form(None, "/BYFORM Do");
    pdf.name("XObject", "Plain", form);
    // Its own dictionary lacks the name, so a reader looks in the page's.
    let inner = pdf.form(Some(dictionary! {}), "/BYNESTED Do");
    let outer = pdf.form(
        Some(dictionary! { "XObject" => dictionary! { "Inner" => inner } }),
        "/Inner Do",
    );
    pdf.name("XObject", "Outer", outer);
    let tiles = pdf.document.add_object(Stream::new(
        dictionary! {
            "PatternType" => 1, "PaintType" => 1, "TilingType" => 1, "XStep" => 9, "YStep" => 9,
            "BBox" => vec![0.into(), 0.into(), 9.into(), 9.into()],
        },
        b"/BYTILES Do".to_vec(),
    ));
    pdf.name("Pattern", "P1", tiles);
    let glyph = pdf.document.add_object(drawing("9 0 d0 /BYGLYPH Do"));
    let font = pdf.document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type3", "CharProcs" => dictionary! { "a" => glyph },
    });
    pdf.name("Font", "T3", font);
    let group = pdf.form(None, "/BYMASK Do");
    pdf.name(
        "ExtGState",
        "GS1",
        dictionary! { "SMask" => dictionary! { "S" => "Luminosity", "G" => group } },
    );
    let removed = pdf.page(drawing("/BYNOBODY Do"));
    let kept = pdf.page(drawing(
        "/Plain Do /Outer Do /Pattern cs /P1 scn 0 0 9 9 re f /GS1 gs BT /T3 9 Tf (a) Tj ET",
    ));
    let stamp = pdf.form(None, "/BYSTAMP Do");
    pdf.document.get_dictionary_mut(kept).unwrap().set(
        "Annots",
        vec![Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "Stamp",
            "Rect" => vec![0.into(), 0.into(), 9.into(), 9.into()],
            "AP" => dictionary! { "N" => stamp },
        })],
    );
    assert_ne!(removed, kept);

    let input = pdf.save();
    let split = ws09_split_instructions(&[(1, 100.0, 100.0)]);
    for output in [
        extract_browser_pdf_pages(&input, &[2]).unwrap().data,
        split_pages_bytes(&input, &split).unwrap().data,
    ] {
        for marker in [
            "BYFORM", "BYNESTED", "BYTILES", "BYGLYPH", "BYMASK", "BYSTAMP",
        ] {
            let document = Document::load_mem(&output).unwrap();
            let picture = document.objects.values().any(|object| {
                object
                    .as_stream()
                    .is_ok_and(|stream| stream.content == marker.as_bytes())
            });
            assert!(picture, "{marker} was lost");
        }
        assert!(!holds(&output, "BYNOBODY"));
    }
}

#[test]
fn a_kept_page_keeps_every_shared_resource_its_content_may_name() {
    let mut cut = drawing(&("/Im1 Do ".repeat(400) + "/Im2 Do"));
    cut.compress().unwrap();
    cut.content.truncate(cut.content.len() - 8);
    for (case, parts) in [
        ("a damaged stream", vec![cut]),
        ("an unknown operator", vec![drawing("/Im1 Do oops /Im2 Do")]),
        ("an open string", vec![drawing("/Im1 Do (open /Im2 Do")]),
        ("an escaped name", vec![drawing("/Im1 Do /I#6D2 Do")]),
        (
            "a name across two streams",
            vec![drawing("/Im1 Do /Im"), drawing("2 Do")],
        ),
    ] {
        let mut pdf = SharedResources::new();
        for number in 1..=2 {
            let picture = pdf.picture(&format!("PICTURE{number}"));
            // What a form names is kept even when the page is not read.
            let own = dictionary! { "XObject" => dictionary! { "Own" => picture } };
            let form = pdf.form(Some(own), "/Own Do");
            pdf.name("XObject", &format!("Im{number}"), form);
        }
        let unused = pdf.picture("PICTURE3");
        pdf.name("XObject", "Im3", unused);
        pdf.page(drawing("/Im2 Do /Im3 Do"));
        let damaged = case == "a damaged stream";
        let parts = parts
            .into_iter()
            .map(|part| Object::Reference(pdf.document.add_object(part)))
            .collect::<Vec<_>>();
        let page = pdf.page(drawing(""));
        pdf.document
            .get_dictionary_mut(page)
            .unwrap()
            .set("Contents", parts);
        let output = extract_browser_pdf_pages(&pdf.save(), &[2]).unwrap().data;
        assert!(
            holds(&output, "PICTURE1") && holds(&output, "PICTURE2"),
            "{case}"
        );
        assert_eq!(holds(&output, "PICTURE3"), damaged, "{case}");
    }
}

/// Whether the kept second page of a file still has the font that only
/// `annotation`, given that font, names. Both pages share their resources.
fn keeps_the_font_of(annotation: impl Fn(&mut Document, ObjectId) -> Dictionary) -> bool {
    let mut pdf = SharedResources::new();
    let font = pdf.document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "NAMEDFACE",
    });
    pdf.name("Font", "Named", font);
    let other = pdf.document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "OTHERFACE",
    });
    pdf.name("Font", "Other", other);
    pdf.page(drawing("BT /Named 9 Tf (a) Tj /Other 9 Tf (a) Tj ET"));
    let kept = pdf.page(drawing(""));
    let mut annotation = annotation(&mut pdf.document, font);
    annotation.set("Type", "Annot");
    annotation.set("Rect", vec![0.into(), 0.into(), 90.into(), 9.into()]);
    pdf.document
        .get_dictionary_mut(kept)
        .unwrap()
        .set("Annots", vec![Object::Dictionary(annotation)]);
    let input = pdf.save();
    let split = ws09_split_instructions(&[(1, 100.0, 100.0)]);
    let outputs = [
        extract_browser_pdf_pages(&input, &[2]).unwrap().data,
        delete_browser_pdf_pages(&input, &[1]).unwrap().data,
        split_pages_bytes(&input, &split).unwrap().data,
    ];
    for output in &outputs {
        // Only an appearance that cannot be read keeps the other font too.
        assert!(!holds(output, "OTHERFACE") || holds(output, "Unreadable"));
    }
    outputs.iter().all(|output| holds(output, "NAMEDFACE"))
}

#[test]
fn a_kept_annotation_keeps_the_font_of_its_default_appearance() {
    let text = || Object::string_literal("0 g /Named 9 Tf");
    assert!(
        keeps_the_font_of(|_, _| dictionary! { "Subtype" => "FreeText", "DA" => text() }),
        "a direct /DA"
    );
    assert!(
        keeps_the_font_of(|document, _| {
            let text = document.add_object(text());
            dictionary! { "Subtype" => "FreeText", "DA" => text }
        }),
        "an indirect /DA"
    );
    assert!(
        keeps_the_font_of(|document, _| {
            let text = document.add_object(text());
            let field = document.add_object(dictionary! { "FT" => "Tx", "DA" => text });
            dictionary! { "Subtype" => "Widget", "Parent" => field }
        }),
        "the /DA of the field above"
    );
    assert!(
        keeps_the_font_of(|document, _| {
            let odd = document.add_object(dictionary! { "Kind" => "Unreadable" });
            dictionary! { "Subtype" => "FreeText", "DA" => odd }
        }),
        "an unreadable /DA"
    );
    assert!(
        keeps_the_font_of(|document, font| {
            let mut form = drawing("");
            form.dict = dictionary! {
                "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 9.into(), 9.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "Local" => font } },
            };
            let form = document.add_object(form);
            dictionary! {
                "Subtype" => "FreeText", "DA" => Object::string_literal("/Local 9 Tf"),
                "AP" => dictionary! { "N" => form },
            }
        }),
        "a font of the appearance"
    );
}

#[test]
fn a_damaged_stream_keeps_every_resource_however_its_filter_is_written() {
    let mut cut = drawing(&("/Im1 Do ".repeat(400) + "/Im2 Do"));
    cut.compress().unwrap();
    cut.content.truncate(cut.content.len() - 8);
    for case in ["a filter array", "an indirect filter", "parameters", "LZW"] {
        let mut pdf = SharedResources::new();
        for number in 1..=2 {
            let picture = pdf.picture(&format!("PICTURE{number}"));
            pdf.name("XObject", &format!("Im{number}"), picture);
        }
        pdf.page(drawing("/Im2 Do"));
        let mut content = cut.clone();
        let flate = Object::Name(b"FlateDecode".to_vec());
        match case {
            "a filter array" => content.dict.set("Filter", vec![flate]),
            "an indirect filter" => {
                let flate = pdf.document.add_object(flate);
                content.dict.set("Filter", vec![Object::Reference(flate)]);
            }
            "parameters" => content.dict.set("DecodeParms", dictionary! {}),
            _ => {
                content.dict.set("Filter", "LZWDecode");
                // "/Im1", then a code that the table does not have yet.
                content.content = vec![0x80, 0x0B, 0xC9, 0x2D, 0xA3, 0x1F, 0xFF];
            }
        }
        pdf.page(content);
        let output = extract_browser_pdf_pages(&pdf.save(), &[2]).unwrap().data;
        assert!(holds(&output, "PICTURE2"), "{case}");
    }
}

#[test]
fn a_kept_page_keeps_what_the_font_of_its_graphics_state_draws() {
    for inline in [false, true] {
        let mut pdf = SharedResources::new();
        let picture = pdf.picture("PICTURE1");
        pdf.name("XObject", "Im1", picture);
        let glyph = pdf.document.add_object(drawing("9 0 d0 /Im1 Do"));
        let font = dictionary! {
            "Type" => "Font", "Subtype" => "Type3", "CharProcs" => dictionary! { "a" => glyph },
        };
        let font = if inline {
            Object::Dictionary(font)
        } else {
            let font = pdf.document.add_object(font);
            Object::Reference(pdf.document.add_object(Object::Reference(font)))
        };
        pdf.name(
            "ExtGState",
            "GS1",
            dictionary! { "Font" => vec![font, 9.into()] },
        );
        pdf.page(drawing("/Im1 Do"));
        pdf.page(drawing("/GS1 gs BT (a) Tj ET"));
        let output = extract_browser_pdf_pages(&pdf.save(), &[2]).unwrap().data;
        assert!(holds(&output, "PICTURE1"), "inline: {inline}");
    }
}
