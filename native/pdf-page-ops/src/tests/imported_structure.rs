// What a document keeps when its pages join another one: field names, calculation and attachments.

/// A one-page invoice: `A` and `B` give `Total`, by the calculation order `order`. With `indirect`
/// the names are objects of their own.
fn invoice(values: [&str; 3], indirect: bool, script: &str) -> Document {
    let (mut document, page) = create_test_document();
    let mut fields = Vec::new();
    for (index, (name, value)) in ["A", "B", "Total"].into_iter().zip(values).enumerate() {
        let mut name = Object::string_literal(name);
        if indirect {
            name = document.add_object(name).into();
        }
        let bottom = 100 + 50 * index as i64;
        let mut field = dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "P" => page, "T" => name,
            "V" => Object::string_literal(value),
            "Rect" => vec![10.into(), bottom.into(), 150.into(), (bottom + 30).into()],
        };
        if index == 2 {
            let action = dictionary! {"S" => "JavaScript", "JS" => Object::string_literal(script)};
            field.set("AA", dictionary! {"C" => action});
        }
        fields.push(Object::Reference(document.add_object(field)));
    }
    let order = document.add_object(Object::Array(vec![fields[2].clone(), fields[0].clone()]));
    document.get_dictionary_mut(page).unwrap().set("Annots", fields.clone());
    document.catalog_mut().unwrap().set(
        "AcroForm",
        dictionary! {
            "Fields" => fields, "CO" => order, "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
        },
    );
    document
}

const SUM: &str = r#"AFSimple_Calculate("SUM", new Array ("A", "B"));"#;

fn saved(mut document: Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

/// The calculation order as (field name, script).
fn calculation_order(document: &Document) -> Vec<(String, String)> {
    let form = document.catalog().unwrap().get(b"AcroForm").unwrap();
    let form = document.dereference(form).unwrap().1.as_dict().unwrap();
    let Ok(order) = form.get(b"CO") else {
        return Vec::new();
    };
    let text = |value: &Object| {
        lopdf::decode_text_string(document.dereference(value).unwrap().1).unwrap()
    };
    let order = document.dereference(order).unwrap().1.as_array().unwrap();
    order
        .iter()
        .map(|field| {
            let field = document.get_dictionary(field.as_reference().unwrap()).unwrap();
            let script = field.get(b"AA").ok().map(|actions| {
                let action = actions.as_dict().unwrap().get(b"C").unwrap();
                text(document.dereference(action).unwrap().1.as_dict().unwrap().get(b"JS").unwrap())
            });
            (text(field.get(b"T").unwrap()), script.unwrap_or_default())
        })
        .collect()
}

fn field_values(document: &Document) -> Vec<(String, String)> {
    form_fields(document).into_iter().map(|(name, value, _)| (name, value)).collect()
}

fn owned(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

/// Writes a made file for a check by qpdf and pdf.js when `EVB_KEEP_COMBINED` names a folder.
fn keep(name: &str, bytes: &[u8]) {
    if let Ok(folder) = std::env::var("EVB_KEEP_COMBINED") {
        std::fs::write(std::path::Path::new(&folder).join(name), bytes).unwrap();
    }
}

#[test]
fn joined_forms_with_the_same_indirect_names_stay_separate_and_calculate() {
    let first = saved(invoice(["1", "2", "3"], true, SUM));
    let second = saved(invoice(["10", "20", "30"], true, SUM));
    let third = saved(invoice(["5", "6", "11"], false, SUM));
    let fields = [
        ("A", "1"), ("B", "2"), ("Total", "3"),
        ("A+1", "10"), ("B+1", "20"), ("Total+1", "30"),
        ("A+2", "5"), ("B+2", "6"), ("Total+2", "11"),
    ];
    let sum = |suffix: &str| format!(r#"AFSimple_Calculate("SUM", new Array ("A{suffix}", "B{suffix}"));"#);
    let order = [
        ("Total", &*sum("")), ("A", ""),
        ("Total+1", &*sum("+1")), ("A+1", ""),
        ("Total+2", &*sum("+2")), ("A+2", ""),
    ];

    let merged = page_structure_bytes(PageStructureEdit::Merge, &[&first, &second, &third]).unwrap().data;
    keep("invoices.pdf", &merged);
    let output = Document::load_mem(&merged).unwrap();
    assert_eq!(field_values(&output), owned(&fields));
    assert_eq!(calculation_order(&output), owned(&order));

    let inserted = insert_browser_pdf_pages(&first, &second, 0).unwrap().data;
    let output = Document::load_mem(&inserted).unwrap();
    assert_eq!(field_values(&output), owned(&fields[..6]));
    assert_eq!(calculation_order(&output), owned(&order[..4]));

    // A document without a form takes the form as it is.
    let plain = saved(create_test_document().0);
    let output = insert_browser_pdf_pages(&plain, &second, 1).unwrap().data;
    let output = Document::load_mem(&output).unwrap();
    assert_eq!(field_values(&output), owned(&[("A", "10"), ("B", "20"), ("Total", "30")]));
    assert_eq!(calculation_order(&output), owned(&order[..2]));
}

#[test]
fn a_calculation_that_cannot_follow_its_renamed_fields_keeps_its_value() {
    let first = saved(invoice(["1", "2", "3"], false, SUM));
    let dynamic = r#"var all = 0; for (var i in names) all += getField(names[i]).value;"#;
    let mut second = invoice(["10", "20", "30"], false, dynamic);
    let validate = dictionary! {"S" => "JavaScript", "JS" => Object::string_literal("event.rc = true;")};
    let page = second.get_pages()[&1];
    let fields = second.get_dictionary(page).unwrap().get(b"Annots").unwrap().as_array().unwrap();
    let id = fields[2].as_reference().unwrap();
    let actions = second.get_dictionary_mut(id).unwrap().get_mut(b"AA").unwrap().as_dict_mut().unwrap();
    actions.set("V", validate);
    let second = saved(second);
    let merged = page_structure_bytes(PageStructureEdit::Merge, &[&first, &second]).unwrap().data;
    let output = Document::load_mem(&merged).unwrap();
    assert_eq!(calculation_order(&output), owned(&[("Total", SUM), ("A", ""), ("A+1", "")]));
    let imported = output.get_pages()[&2];
    let widgets = output.get_dictionary(imported).unwrap().get(b"Annots").unwrap().as_array().unwrap();
    let total = output.get_dictionary(widgets[2].as_reference().unwrap()).unwrap();
    assert_eq!(total.get(b"V").unwrap().as_str().unwrap(), b"30");
    let actions = total.get(b"AA").unwrap().as_dict().unwrap();
    assert!(!actions.has(b"C"));
    assert!(actions.has(b"V"));
    // Nothing is renamed, so nothing has to be followed.
    let plain = saved(create_test_document().0);
    let merged = page_structure_bytes(PageStructureEdit::Merge, &[&plain, &second]).unwrap().data;
    let output = Document::load_mem(&merged).unwrap();
    assert_eq!(calculation_order(&output), owned(&[("Total", dynamic), ("A", "")]));
}

fn scripted_invoice(values: [&str; 3], suffix: &str, init: &str, calculation: &str) -> Vec<u8> {
    let mut pdf = invoice(values, false, calculation);
    let font = pdf.add_object(dictionary! {"Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica"});
    let resources = dictionary! {"Font" => dictionary! {"Helv" => font}};
    let page = pdf.get_pages()[&1];
    let page = pdf.get_dictionary_mut(page).unwrap();
    page.set("Resources", resources.clone());
    page.set("MediaBox", vec![0.into(), 0.into(), 200.into(), 300.into()]);
    let widgets = page.get(b"Annots").unwrap().as_array().unwrap().clone();
    for (name, widget) in ["A", "B", "Total"].into_iter().zip(&widgets) {
        let field = pdf.get_dictionary_mut(widget.as_reference().unwrap()).unwrap();
        field.set("T", Object::string_literal(format!("{name}{suffix}")));
    }
    let total = pdf.get_dictionary_mut(widgets[2].as_reference().unwrap()).unwrap();
    let actions = total.get_mut(b"AA").unwrap().as_dict_mut().unwrap();
    actions.set("V", dictionary! {"S" => "JavaScript", "JS" => Object::string_literal("event.rc = true;")});
    let action = pdf.add_object(dictionary! {"S" => "JavaScript", "JS" => Object::string_literal(init)});
    let names = pdf.add_object(dictionary! {
        "JavaScript" => dictionary! {"Names" => vec![Object::string_literal("init"), action.into()]},
    });
    let catalog = pdf.catalog_mut().unwrap();
    catalog.set("Names", names);
    let form = catalog.get_mut(b"AcroForm").unwrap().as_dict_mut().unwrap();
    form.set("DR", resources);
    form.set("CO", vec![widgets[2].clone()]);
    saved(pdf)
}

fn check_imported_total(case: &str, first: &[u8], second: &[u8], expected: &[(&str, &str)]) {
    let merged = page_structure_bytes(PageStructureEdit::Merge, &[first, second]).unwrap().data;
    let inserted = insert_browser_pdf_pages(first, second, 0).unwrap().data;
    keep(&format!("{case}-source.pdf"), second);
    keep(&format!("{case}-merge.pdf"), &merged);
    keep(&format!("{case}-insert.pdf"), &inserted);
    for (bytes, imported_page) in [(&merged, 2), (&inserted, 1)] {
        let output = Document::load_mem(bytes).unwrap();
        assert_eq!(calculation_order(&output), owned(expected));
        assert!(catalog_names(&output, b"JavaScript").is_empty());
        assert_eq!(field_values(&output)[2], ("Total".into(), "3".into()));
        let page = output.get_dictionary(output.get_pages()[&imported_page]).unwrap();
        let widgets = page.get(b"Annots").unwrap().as_array().unwrap();
        let total = output.get_dictionary(widgets[2].as_reference().unwrap()).unwrap();
        assert_eq!(total.get(b"V").unwrap().as_str().unwrap(), b"30");
        let actions = total.get(b"AA").unwrap().as_dict().unwrap();
        assert_eq!(actions.has(b"C"), expected.len() == 2);
        let validation = actions.get(b"V").unwrap().as_dict().unwrap();
        assert_eq!(validation.get(b"JS").unwrap().as_str().unwrap(), b"event.rc = true;");
    }
}

#[test]
fn a_calculation_using_a_cached_field_from_a_dropped_document_script_is_detached() {
    let init = r#"var qtyField = this.getField("A");"#;
    let calc = r#"event.value=Number(qtyField.value)+Number(this.getField("B").value);"#;
    let first = scripted_invoice(["1", "2", "3"], "", init, calc);
    let second = scripted_invoice(["10", "20", "30"], "", init, calc);
    check_imported_total("cached", &first, &second, &[]);

    // Some readers also run a field's calculation when it is missing from /CO.
    let mut unordered = Document::load_mem(&second).unwrap();
    unordered.catalog_mut().unwrap().get_mut(b"AcroForm").unwrap().as_dict_mut().unwrap().remove(b"CO");
    check_imported_total("unordered", &first, &saved(unordered), &[]);
}

#[test]
fn a_dropped_document_helper_is_not_called_even_without_field_name_clashes() {
    let init = r#"function amount(){return Number(getField("A").value)+Number(getField("B").value);}"#;
    let calc = "event.value=amount();";
    let first = scripted_invoice(["1", "2", "3"], "", init, calc);
    let other = init.replace("\"A\"", "\"AX\"").replace("\"B\"", "\"BX\"");
    let second = scripted_invoice(["10", "20", "30"], "X", &other, calc);
    check_imported_total("helper", &first, &second, &[]);
}

#[test]
fn a_self_contained_calculation_survives_a_dropped_document_script() {
    let init = "var other = 10;";
    let calc = r#"event.value=Number(this.getField("A").value)+Number(getField("B").value);"#;
    let first = scripted_invoice(["1", "2", "3"], "", init, calc);
    let second = scripted_invoice(["10", "20", "30"], "", init, calc);
    let followed = r#"event.value=Number(this.getField("A+1").value)+Number(getField("B+1").value);"#;
    check_imported_total("literal", &first, &second, &[("Total", calc), ("Total+1", followed)]);

    let second = scripted_invoice(["10", "20", "30"], "", init, SUM);
    let followed = r#"AFSimple_Calculate("SUM", new Array ("A+1", "B+1"));"#;
    check_imported_total("sum", &first, &second, &[("Total", calc), ("Total+1", followed)]);
}

fn plain_invoice(suffix: &str, calc: &str) -> Document {
    let bytes = scripted_invoice(["10", "20", "30"], suffix, "", calc);
    let mut pdf = Document::load_mem(&bytes).unwrap();
    pdf.catalog_mut().unwrap().remove(b"Names");
    pdf
}

#[test]
fn renamed_fields_never_use_an_alias_or_the_old_target_name() {
    let first = scripted_invoice(["1", "2", "3"], "", "", SUM);
    for (case, calc) in [
        ("alias", r#"var doc=this; var k="A"; event.value=Number(doc["getField"](k).value)+Number(doc["getField"]("B").value);"#),
        ("target", r#"event.value=event.target.name==="Total"?Number(getField("A").value)+Number(getField("B").value):0;"#),
    ] {
        let second = saved(plain_invoice("", calc));
        check_imported_total(case, &first, &second, &[("Total", SUM)]);
    }
    let calc = r#"var k="AX"; event.value=Number(getField(k).value)+Number(getField("BX").value);"#;
    let other = saved(plain_invoice("X", calc));
    // Disjoint names do not prove that a computed lookup stays local.
    check_imported_total("dynamic", &first, &other, &[("Total", SUM)]);
    let calc = r#"event.value=Number(getField("AX").value)+Number(getField("BX").value);"#;
    let other = saved(plain_invoice("X", calc));
    check_imported_total("unchanged", &first, &other, &[("Total", SUM), ("TotalX", calc)]);
}

#[test]
fn format_and_validation_follow_literal_names_and_report_unsafe_scripts() {
    let first = scripted_invoice(["1", "2", "3"], "", "", SUM);
    let mut pdf = plain_invoice("", SUM);
    let page = pdf.get_pages()[&1];
    let widgets = pdf.get_dictionary(page).unwrap().get(b"Annots").unwrap().as_array().unwrap().clone();
    let js = |script: &str| dictionary! {"S" => "JavaScript", "JS" => Object::string_literal(script)};
    let format = r#"event.value="For "+this.getField("A").value+": "+event.value;"#;
    let validate = r#"event.rc=Number(event.value)>=Number(getField("A").value);"#;
    let unsafe_js = js("event.value=event.target.name;");
    pdf.get_dictionary_mut(widgets[0].as_reference().unwrap()).unwrap().set("AA",
        dictionary! {"F" => unsafe_js.clone(), "V" => unsafe_js});
    pdf.get_dictionary_mut(widgets[1].as_reference().unwrap()).unwrap().set("AA",
        dictionary! {"F" => js(format), "V" => js(validate)});
    let second = saved(pdf);
    let mut merged = Vec::new();
    let report = merge_sources(&[(&first[..], first.len() as u64), (&second[..], second.len() as u64)], &mut merged).unwrap();
    assert_eq!(report.disabled_actions, [
        DisabledAction {input: 0, action: FormAction::Script},
        DisabledAction {input: 1, action: FormAction::Formatting},
        DisabledAction {input: 1, action: FormAction::Validation},
    ]);
    let inserted = insert_browser_pdf_pages(&first, &second, 0).unwrap().data;
    for (bytes, at) in [(&merged, 2), (&inserted, 1)] {
        let out = Document::load_mem(bytes).unwrap();
        let widgets = out.get_dictionary(out.get_pages()[&at]).unwrap().get(b"Annots").unwrap().as_array().unwrap();
        let a = out.get_dictionary(widgets[0].as_reference().unwrap()).unwrap();
        assert!(!a.has(b"AA"));
        assert_eq!(a.get(b"V").unwrap().as_str().unwrap(), b"10");
        let b = out.get_dictionary(widgets[1].as_reference().unwrap()).unwrap();
        let actions = b.get(b"AA").unwrap().as_dict().unwrap();
        for (key, script) in [(b"F", format), (b"V", validate)] {
            let action = actions.get(key).unwrap().as_dict().unwrap();
            assert_eq!(action.get(b"JS").unwrap().as_str().unwrap(), script.replace("\"A\"", "\"A+1\"").as_bytes());
        }
    }
}

#[test]
fn a_calculation_in_a_packed_shared_script_follows_and_a_damaged_order_is_left_out() {
    let first = saved(invoice(["1", "2", "3"], false, SUM));
    let mut second = invoice(["10", "20", "30"], false, SUM);
    let mut stream = Stream::new(Dictionary::new(), SUM.repeat(20).into_bytes());
    stream.compress().unwrap();
    assert!(stream.dict.has(b"Filter"));
    let script = second.add_object(stream);
    let action = second.add_object(dictionary! {"S" => "JavaScript", "JS" => script});
    let (total, a) = {
        let page = second.get_pages()[&1];
        let fields = second.get_dictionary(page).unwrap().get(b"Annots").unwrap().as_array().unwrap();
        (fields[2].as_reference().unwrap(), fields[0].as_reference().unwrap())
    };
    for field in [total, a] {
        second.get_dictionary_mut(field).unwrap().set("AA", dictionary! {"C" => action});
    }
    // The order also names an object that is gone, one that is no field, and a number.
    let order = vec![Object::Reference((900, 0)), script.into(), 7.into(), total.into(), a.into()];
    let form = second.catalog_mut().unwrap().get_mut(b"AcroForm").unwrap().as_dict_mut().unwrap();
    form.set("CO", order);
    let merged = page_structure_bytes(PageStructureEdit::Merge, &[&first, &saved(second.clone())]).unwrap().data;
    let output = Document::load_mem(&merged).unwrap();
    let followed = SUM.replace(r#""A""#, r#""A+1""#).replace(r#""B""#, r#""B+1""#).repeat(20);
    assert_eq!(
        calculation_order(&output),
        owned(&[("Total", SUM), ("A", ""), ("Total+1", &followed), ("A+1", &followed)])
    );

    let form = second.catalog_mut().unwrap().get_mut(b"AcroForm").unwrap().as_dict_mut().unwrap();
    form.set("CO", 7);
    let merged = page_structure_bytes(PageStructureEdit::Merge, &[&first, &saved(second)]).unwrap().data;
    let output = Document::load_mem(&merged).unwrap();
    assert_eq!(calculation_order(&output), owned(&[("Total", SUM), ("A", "")]));
}

/// A one-page document with files attached: (key, shown name, contents).
fn with_attachments(files: &[(&str, &str, &str)]) -> Document {
    let (mut document, _) = create_test_document();
    let mut names = Vec::new();
    for (key, shown, contents) in files {
        let stream = Stream::new(dictionary! {"Type" => "EmbeddedFile"}, contents.as_bytes().to_vec());
        let stream = document.add_object(stream);
        let file = document.add_object(dictionary! {
            "Type" => "Filespec", "F" => lopdf::text_string(shown), "UF" => lopdf::text_string(shown),
            "EF" => dictionary! {"F" => stream},
        });
        names.extend([lopdf::text_string(key), file.into()]);
    }
    let leaf = document.add_object(dictionary! {"Names" => names});
    let tree = document.add_object(dictionary! {"Kids" => vec![Object::Reference(leaf)]});
    document.catalog_mut().unwrap().set("Names", dictionary! {"EmbeddedFiles" => tree});
    document
}

/// The attached files of a made document as (key, shown name, contents).
fn attachments(document: &Document) -> Vec<(String, String, String)> {
    let names = document.catalog().unwrap().get(b"Names").unwrap().as_dict().unwrap();
    let tree = document.dereference(names.get(b"EmbeddedFiles").unwrap()).unwrap().1;
    let pairs = tree.as_dict().unwrap().get(b"Names").unwrap().as_array().unwrap();
    pairs
        .chunks_exact(2)
        .map(|pair| {
            let file = document.dereference(&pair[1]).unwrap().1.as_dict().unwrap();
            let shown = lopdf::decode_text_string(file.get(b"UF").unwrap()).unwrap();
            assert_eq!(lopdf::decode_text_string(file.get(b"F").unwrap()).unwrap(), shown);
            let stream = file.get(b"EF").unwrap().as_dict().unwrap().get(b"F").unwrap();
            let stream = document.dereference(stream).unwrap().1.as_stream().unwrap();
            let contents = String::from_utf8(stream.content.clone()).unwrap();
            (lopdf::decode_text_string(&pair[0]).unwrap(), shown, contents)
        })
        .collect()
}

fn merged_with_damage(inputs: &[&[u8]]) -> (Document, Vec<usize>, Vec<u8>) {
    let inputs: Vec<_> = inputs.iter().map(|bytes| (*bytes, bytes.len() as u64)).collect();
    let mut output = Vec::new();
    let merged = merge_sources(&inputs, &mut output).unwrap();
    assert_eq!(merged.page_count as usize, inputs.len());
    (Document::load_mem(&output).unwrap(), merged.damaged_attachments, output)
}

fn files(files: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
    files.iter().map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string())).collect()
}

#[test]
fn attached_files_of_every_input_are_kept_under_names_of_their_own() {
    let first = saved(with_attachments(&[("data.xml", "data.xml", "1"), ("note", "note", "2")]));
    let second = saved(with_attachments(&[
        ("a.txt", "a.txt", "3"), ("data.xml", "data.xml", "4"), ("key", "note", "5"),
    ]));
    let third = saved(with_attachments(&[("data.xml", "data.xml", "6"), ("счёт.xml", "счёт.xml", "7")]));
    let (output, damaged, bytes) = merged_with_damage(&[&first, &second, &third]);
    keep("attachments.pdf", &bytes);
    assert!(damaged.is_empty());
    // Sorted by key, as a name tree must be.
    let expected = files(&[
        ("a.txt", "a.txt", "3"), ("data (2).xml", "data (2).xml", "4"),
        ("data (3).xml", "data (3).xml", "6"), ("data.xml", "data.xml", "1"),
        ("key", "note (2)", "5"), ("note", "note", "2"), ("счёт.xml", "счёт.xml", "7"),
    ]);
    assert_eq!(attachments(&output), expected);

    let output = insert_browser_pdf_pages(&first, &third, 0).unwrap().data;
    let output = Document::load_mem(&output).unwrap();
    let expected = files(&[
        ("data (2).xml", "data (2).xml", "6"), ("data.xml", "data.xml", "1"),
        ("note", "note", "2"), ("счёт.xml", "счёт.xml", "7"),
    ]);
    assert_eq!(attachments(&output), expected);
}

#[test]
fn a_damaged_list_of_attached_files_is_reported_and_its_readable_files_are_kept() {
    let first = saved(with_attachments(&[("one", "one", "1")]));
    let mut second = with_attachments(&[("two", "two", "2"), ("lost", "lost", "3")]);
    let leaf = {
        let names = second.catalog().unwrap().get(b"Names").unwrap().as_dict().unwrap();
        let tree = names.get(b"EmbeddedFiles").unwrap().as_reference().unwrap();
        let kids = second.get_dictionary(tree).unwrap().get(b"Kids").unwrap().as_array().unwrap();
        kids[0].as_reference().unwrap()
    };
    let names = second.get_dictionary_mut(leaf).unwrap().get_mut(b"Names").unwrap();
    names.as_array_mut().unwrap()[3] = Object::Reference((900, 0));
    let second = saved(second);
    let (output, damaged, bytes) = merged_with_damage(&[&first, &second]);
    keep("damaged-attachments.pdf", &bytes);
    assert_eq!(damaged, [1]);
    assert_eq!(attachments(&output), files(&[("one", "one", "1"), ("two", "two", "2")]));

    // A broken reference in the primary file must not stop the merge either.
    let (output, damaged, _) = merged_with_damage(&[&second, &first]);
    assert_eq!(damaged, [0]);
    assert_eq!(attachments(&output), files(&[("one", "one", "1"), ("two", "two", "2")]));

    // A list that cannot be read at all, and one that is not there.
    for (list, expected) in [
        (Object::Reference((900, 0)), vec![1]),
        (Object::Integer(5), vec![1]),
        (dictionary! {"Names" => 5}.into(), vec![1]),
        (dictionary! {"Names" => vec![Object::string_literal("odd")]}.into(), vec![1]),
        (Object::Null, vec![]),
        (dictionary! {"Names" => Vec::<Object>::new()}.into(), vec![]),
    ] {
        let mut second = create_test_document().0;
        let names = dictionary! {"EmbeddedFiles" => list.clone()};
        second.catalog_mut().unwrap().set("Names", names);
        let (output, damaged, _) = merged_with_damage(&[&first, &saved(second)]);
        assert_eq!(damaged, expected, "{list:?}");
        assert_eq!(catalog_names_of_kids(&output), ["one"], "{list:?}");
    }
}

/// The keys of the first list, which is left as it was: one node of kids.
fn catalog_names_of_kids(document: &Document) -> Vec<String> {
    let names = document.catalog().unwrap().get(b"Names").unwrap().as_dict().unwrap();
    let tree = document.dereference(names.get(b"EmbeddedFiles").unwrap()).unwrap().1;
    let kids = tree.as_dict().unwrap().get(b"Kids").unwrap().as_array().unwrap();
    let leaf = document.dereference(&kids[0]).unwrap().1.as_dict().unwrap();
    let names = leaf.get(b"Names").unwrap().as_array().unwrap();
    names.chunks_exact(2).map(|pair| lopdf::decode_text_string(&pair[0]).unwrap()).collect()
}

#[test]
fn a_combined_invoice_keeps_its_associated_file_and_its_attachment_as_one_file() {
    let mut inputs = Vec::new();
    for value in ["one", "two"] {
        let mut pdf = with_attachments(&[("invoice.xml", "invoice.xml", value)]);
        let spec = pdf.objects.iter().find_map(|(&id, obj)| {
            obj.as_dict().is_ok_and(|dict| dict.has(b"EF")).then_some(id)
        }).unwrap();
        pdf.get_dictionary_mut(spec).unwrap().set("AFRelationship", "Data");
        pdf.catalog_mut().unwrap().set("AF", vec![Object::Reference(spec)]);
        inputs.push(saved(pdf));
    }
    let (output, damaged, bytes) = merged_with_damage(&[&inputs[0], &inputs[1]]);
    keep("associated.pdf", &bytes);
    assert!(damaged.is_empty());
    let catalog = output.catalog().unwrap();
    let associated = catalog.get(b"AF").unwrap().as_array().unwrap();
    assert_eq!(associated.len(), 2);
    let names = catalog.get(b"Names").unwrap().as_dict().unwrap();
    let tree = names.get(b"EmbeddedFiles").unwrap().as_dict().unwrap();
    let pairs = tree.get(b"Names").unwrap().as_array().unwrap();
    // The numbered name sorts before the original.
    assert_eq!(associated, &[pairs[3].clone(), pairs[1].clone()]);
    assert_eq!(attachments(&output), files(&[
        ("invoice (2).xml", "invoice (2).xml", "two"),
        ("invoice.xml", "invoice.xml", "one"),
    ]));
}

/// Two fields and a pushbutton. The button can also run an action after its first one.
fn form_with_button(suffix: &str, action: Dictionary) -> Vec<u8> {
    let mut pdf = plain_invoice(suffix, SUM);
    let page = pdf.get_pages()[&1];
    let fields = pdf.get_dictionary(page).unwrap().get(b"Annots").unwrap().as_array().unwrap();
    let id = fields[2].as_reference().unwrap();
    let button = pdf.get_dictionary_mut(id).unwrap();
    button.set("FT", "Btn");
    button.set("Ff", 65536);
    button.set("T", Object::string_literal(format!("Button{suffix}")));
    button.remove(b"AA");
    button.remove(b"V");
    button.set("A", action);
    let form = pdf.catalog_mut().unwrap().get_mut(b"AcroForm").unwrap().as_dict_mut().unwrap();
    form.remove(b"CO");
    saved(pdf)
}

fn button_actions(first: &[u8], second: &[u8], mut check: impl FnMut(&Document, &[Object], &[Object])) -> Vec<DisabledAction> {
    let mut out = Vec::new();
    let report = merge_sources(&[(first, first.len() as u64), (second, second.len() as u64)], &mut out).unwrap();
    let inserted = insert_browser_pdf_pages(first, second, 0).unwrap().data;
    for (bytes, primary, other) in [(&out, 1, 2), (&inserted, 2, 1)] {
        let pdf = Document::load_mem(bytes).unwrap();
        let widgets = |page| pdf.get_dictionary(pdf.get_pages()[&page]).unwrap().get(b"Annots").unwrap().as_array().unwrap();
        check(&pdf, widgets(primary), widgets(other));
    }
    report.disabled_actions
}

fn form_button<'a>(pdf: &'a Document, widgets: &[Object]) -> &'a Dictionary {
    pdf.get_dictionary(widgets[2].as_reference().unwrap()).unwrap()
}

#[test]
fn reset_and_submit_are_scoped_even_without_a_name_clash() {
    let send = dictionary! {"S" => "SubmitForm", "F" => Object::string_literal("https://example.invalid/"), "Flags" => 4};
    let first = form_with_button("", send.clone());
    let second = form_with_button("X", dictionary! {
        "S" => "ResetForm", "Flags" => 1, "Fields" => vec![Object::string_literal("AX")], "Next" => send,
    });
    let lost = button_actions(&first, &second, |pdf, host, other| {
        let a = form_button(pdf, host).get(b"A").unwrap().as_dict().unwrap();
        let b = form_button(pdf, other).get(b"A").unwrap().as_dict().unwrap();
        let next = b.get(b"Next").unwrap().as_dict().unwrap();
        assert_eq!(a.get(b"Fields").unwrap().as_array().unwrap(), host);
        assert_eq!(b.get(b"Fields").unwrap().as_array().unwrap(), &other[1..]);
        assert_eq!(b.get(b"Flags").unwrap().as_i64().unwrap(), 0);
        assert_eq!(next.get(b"Fields").unwrap().as_array().unwrap(), other);
        assert_eq!(next.get(b"Flags").unwrap().as_i64().unwrap(), 4);
    });
    assert!(lost.is_empty());
}

#[test]
fn a_second_button_reads_and_resets_its_own_field() {
    let set = r#"this.getField("A").value=77;"#;
    let action = dictionary! {"S"=>"JavaScript", "JS"=>Object::string_literal(set),
        "Next"=>dictionary! {"S"=>"ResetForm", "Fields"=>vec![Object::string_literal("A")]}};
    let input = form_with_button("", action);
    let lost = button_actions(&input, &input, |pdf, host, other| {
        for (fields, expected) in [(host, set), (other, r#"this.getField("A+1").value=77;"#)] {
            let button = form_button(pdf, fields).get(b"A").unwrap().as_dict().unwrap();
            assert_eq!(button.get(b"JS").unwrap().as_str().unwrap(), expected.as_bytes());
            let reset = button.get(b"Next").unwrap().as_dict().unwrap();
            assert_eq!(reset.get(b"Fields").unwrap().as_array().unwrap(), &fields[..1]);
        }
    });
    assert!(lost.is_empty());
}

#[test]
fn an_unsafe_button_is_disabled_without_promoting_its_successor() {
    let primary = form_with_button("", dictionary! {"S"=>"SubmitForm", "Flags"=>256, "F"=>Object::string_literal("https://example.invalid/")});
    for (action, kind) in [
        (dictionary! {"S"=>"SubmitForm", "Fields"=>vec![Object::string_literal("A")], "F"=>Object::string_literal("https://example.invalid/")}, FormAction::Submit),
        (dictionary! {"S"=>"ResetForm", "Fields"=>vec![Object::string_literal("Missing")]}, FormAction::Reset),
        (dictionary! {"S"=>"ResetForm", "Fields"=>Vec::<Object>::new()}, FormAction::Reset),
        (dictionary! {"S"=>"JavaScript", "JS"=>Object::string_literal("this.getField(name).value=0;")}, FormAction::Button),
    ] {
        let mut action = action;
        action.set("Next", dictionary! {"S"=>"ResetForm"});
        let second = form_with_button("", action);
        let lost = button_actions(&primary, &second, |pdf, host, other| {
            assert!(!form_button(pdf, host).has(b"A"));
            assert!(!form_button(pdf, other).has(b"A"));
        });
        assert_eq!(lost, [DisabledAction {input:0, action:FormAction::Submit}, DisabledAction {input:1, action:kind}]);
    }
}

#[test]
fn a_named_group_and_a_direct_reference_select_only_their_own_children() {
    let bytes = form_with_button("", dictionary! {"S"=>"ResetForm"});
    let mut pdf = Document::load_mem(&bytes).unwrap();
    let page = pdf.get_pages()[&1];
    let fields = pdf.get_dictionary(page).unwrap().get(b"Annots").unwrap().as_array().unwrap().clone();
    let group = pdf.add_object(dictionary! {"T"=>Object::string_literal("Pair"), "Kids"=>fields[..2].to_vec()});
    for field in &fields[..2] {
        pdf.get_dictionary_mut(field.as_reference().unwrap()).unwrap().set("Parent", group);
    }
    let first = pdf.add_object(dictionary! {"S"=>"ResetForm", "Fields"=>vec![fields[0].clone()]});
    let second = dictionary! {"S"=>"ResetForm", "Flags"=>1, "Fields"=>vec![Object::string_literal("Pair.A"),fields[2].clone()]};
    let next = pdf.add_object(Object::Array(vec![first.into(), second.into()]));
    let reset = dictionary! {"S"=>"ResetForm", "Fields"=>vec![Object::string_literal("Pair")], "Next"=>next};
    let action = pdf.add_object(reset);
    pdf.get_dictionary_mut(fields[2].as_reference().unwrap()).unwrap().set("A",action);
    pdf.catalog_mut().unwrap().get_mut(b"AcroForm").unwrap().as_dict_mut().unwrap().set("Fields",vec![group.into(),fields[2].clone()]);
    let bytes = saved(pdf);
    let lost = button_actions(&bytes,&bytes, |pdf, host, other| {
        for fields in [host,other] {
            let a = form_button(pdf,fields).get(b"A").unwrap().as_dict().unwrap();
            assert_eq!(a.get(b"Fields").unwrap().as_array().unwrap(), &fields[..2]);
            let next = a.get(b"Next").unwrap().as_array().unwrap();
            for (i,action) in next.iter().enumerate() {
                assert_eq!(action.as_dict().unwrap().get(b"Fields").unwrap().as_array().unwrap(), &fields[i..=i]);
            }
            assert_eq!(next.len(),2);
        }
    });
    assert!(lost.is_empty());
}

/// Rate is data in the form, with no widget in a page annotation list.
#[test]
fn fields_without_widgets_keep_their_own_values_and_reset_targets() {
    let input = |value: &str, button: bool| {
        let (mut doc, page) = create_test_document();
        let value = doc.add_object(Object::string_literal(value));
        let rate = doc.add_object(
            dictionary! {"FT" => "Tx", "T" => Object::string_literal("Rate"), "V" => value},
        );
        let mut fields = vec![Object::Reference(rate)];
        if button {
            let action =
                dictionary! {"S" => "ResetForm", "Fields" => vec![Object::string_literal("Rate")]};
            let clear = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget", "P" => page, "FT" => "Btn", "Ff" => 65536,
                "T" => Object::string_literal("Clear"), "A" => action,
                "Rect" => vec![10.into(),20.into(),110.into(),50.into()],
            });
            doc.get_dictionary_mut(page)
                .unwrap()
                .set("Annots", vec![Object::Reference(clear)]);
            fields.push(Object::Reference(clear));
        }
        let fields = doc.add_object(Object::Array(fields));
        doc.catalog_mut().unwrap().set(
            "AcroForm",
            dictionary! {"Fields" => fields, "DA" => Object::string_literal("/Helv 12 Tf 0 g")},
        );
        saved(doc)
    };
    for button in [false, true] {
        let first = input("5", button);
        let next = input("10", button);
        let (_, _, merged) = merged_with_damage(&[&first, &next]);
        let inserted = insert_browser_pdf_pages(&first, &next, 0).unwrap().data;
        for bytes in [merged, inserted] {
            let out = Document::load_mem(&bytes).unwrap();
            let form = out
                .catalog()
                .unwrap()
                .get_deref(b"AcroForm", &out)
                .unwrap()
                .as_dict()
                .unwrap();
            let fields = form.get_deref(b"Fields", &out).unwrap().as_array().unwrap();
            let named = |name: &str| {
                fields
                    .iter()
                    .find(|field| {
                        let dict = out.get_dictionary(field.as_reference().unwrap()).unwrap();
                        lopdf::decode_text_string(dict.get(b"T").unwrap()).unwrap() == name
                    })
                    .unwrap_or_else(|| panic!("missing field {name}"))
            };
            for (suffix, expected) in [("", "5"), ("+1", "10")] {
                let rate = named(&format!("Rate{suffix}"));
                let field = out.get_dictionary(rate.as_reference().unwrap()).unwrap();
                assert_eq!(
                    field.get_deref(b"V", &out).unwrap().as_str().unwrap(),
                    expected.as_bytes()
                );
                if button {
                    let clear = named(&format!("Clear{suffix}"));
                    let field = out.get_dictionary(clear.as_reference().unwrap()).unwrap();
                    let action = field.get_deref(b"A", &out).unwrap().as_dict().unwrap();
                    assert_eq!(
                        action.get(b"Fields").unwrap().as_array().unwrap(),
                        std::slice::from_ref(rate)
                    );
                }
            }
        }
    }
}

#[test]
fn missing_form_fonts_do_not_bind_to_another_inputs_font() {
    let input = |font: bool, local: bool| {
        let mut doc = plain_invoice("", SUM);
        let page = doc.get_pages()[&1];
        let id = doc
            .get_dictionary(page)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .as_reference()
            .unwrap();
        let da = Object::string_literal("/Absent 12 Tf 0 g");
        if local {
            doc.get_dictionary_mut(id).unwrap().set("DA", da.clone());
        }
        let courier = doc.add_object(
            dictionary! {"Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier"},
        );
        let form = doc
            .catalog_mut()
            .unwrap()
            .get_mut(b"AcroForm")
            .unwrap()
            .as_dict_mut()
            .unwrap();
        if !local {
            form.set("DA", da);
        }
        if font {
            form.get_mut(b"DR")
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .get_mut(b"Font")
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("Absent", courier);
        }
        saved(doc)
    };
    for local in [false, true] {
        for primary in [false, true] {
            let first = input(primary, local);
            let second = input(!primary, local);
            let (_, _, merged) = merged_with_damage(&[&first, &second]);
            let inserted = insert_browser_pdf_pages(&first, &second, 0).unwrap().data;
            for bytes in [merged, inserted] {
                let out = Document::load_mem(&bytes).unwrap();
                let form = out
                    .catalog()
                    .unwrap()
                    .get_deref(b"AcroForm", &out)
                    .unwrap()
                    .as_dict()
                    .unwrap();
                let fonts = form
                    .get_deref(b"DR", &out)
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get_deref(b"Font", &out)
                    .unwrap()
                    .as_dict()
                    .unwrap();
                for (name, _, da) in form_fields(&out) {
                    if name != "A" && name != "A+1" {
                        continue;
                    }
                    let key = da
                        .split_whitespace()
                        .next()
                        .unwrap()
                        .trim_start_matches('/');
                    let courier = fonts
                        .get_deref(key.as_bytes(), &out)
                        .ok()
                        .and_then(|f| f.as_dict().ok()?.get(b"BaseFont").ok()?.as_name().ok())
                        == Some(b"Courier");
                    assert_eq!(courier, (name == "A") == primary, "{name} {da}");
                }
            }
        }
    }
}

#[test]
fn disjoint_forms_never_borrow_validation_or_format_helpers() {
    let input = |suffix: &str| {
        let init = format!(r#"function valid(v){{return v>=getField("A{suffix}").value;}}"#);
        let bytes = scripted_invoice(["10", "20", "30"], suffix, &init, SUM);
        let mut doc = Document::load_mem(&bytes).unwrap();
        let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
        let id = page.get(b"Annots").unwrap().as_array().unwrap()[1]
            .as_reference()
            .unwrap();
        let js = |s: &str| dictionary! {"S" => "JavaScript", "JS" => Object::string_literal(s)};
        doc.get_dictionary_mut(id).unwrap().set("AA", dictionary! {
            "V" => js("event.rc=valid(event.value);"), "F" => js("event.value=valid(event.value);")
        });
        saved(doc)
    };
    let first = input("");
    let second = input("X");
    let mut merged = Vec::new();
    let report = merge_sources(
        &[
            (&first[..], first.len() as u64),
            (&second[..], second.len() as u64),
        ],
        &mut merged,
    )
    .unwrap();
    for kind in [FormAction::Validation, FormAction::Formatting] {
        assert!(report.disabled_actions.contains(&DisabledAction {
            input: 1,
            action: kind
        }));
    }
    let inserted = insert_browser_pdf_pages(&first, &second, 0).unwrap().data;
    for (bytes, page) in [(merged, 2), (inserted, 1)] {
        let out = Document::load_mem(&bytes).unwrap();
        let page = out.get_dictionary(out.get_pages()[&page]).unwrap();
        let id = page.get(b"Annots").unwrap().as_array().unwrap()[1]
            .as_reference()
            .unwrap();
        let field = out.get_dictionary(id).unwrap();
        assert!(!field.has(b"AA"));
        assert_eq!(field.get(b"V").unwrap().as_str().unwrap(), b"20");
    }
}

fn form_with_signature_or_xfa(signed: bool, xfa: bool, pure: bool) -> Vec<u8> {
    let (mut doc, page) = create_test_document();
    let mut sig = dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "P" => page, "FT" => "Sig",
        "T" => Object::string_literal("Approval"), "Rect" => vec![0.into(),0.into(),100.into(),30.into()]
    };
    if signed {
        let value = doc.add_object(dictionary! {
            "Type" => "Sig", "ByteRange" => vec![0.into(), 12.into(), 42.into(), 24.into()],
            "Contents" => Object::string_literal("test")
        });
        sig.set("V", value);
        doc.catalog_mut()
            .unwrap()
            .set("Perms", dictionary! {"DocMDP" => value});
    }
    let mut fields = Vec::new();
    if !pure {
        fields.push(Object::Reference(doc.add_object(sig)));
    }
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Annots", fields.clone());
    let mut form = dictionary! {"Fields" => fields, "SigFlags" => 1};
    if xfa {
        form.set(
            "XFA",
            doc.add_object(Stream::new(Dictionary::new(), b"<xdp/>".to_vec())),
        );
    }
    doc.catalog_mut().unwrap().set("AcroForm", form);
    saved(doc)
}

#[test]
fn signed_and_hybrid_inputs_are_reported_and_empty_signatures_are_kept() {
    let signed = form_with_signature_or_xfa(true, true, false);
    let blank = form_with_signature_or_xfa(false, false, false);
    for (first, second, input) in [(&signed, &blank, 0), (&blank, &signed, 1)] {
        let mut merged = Vec::new();
        let report = merge_sources(
            &[
                (&first[..], first.len() as u64),
                (&second[..], second.len() as u64),
            ],
            &mut merged,
        )
        .unwrap();
        assert_eq!(report.disabled_actions.len(), 2);
        assert!(report.disabled_actions.iter().all(|a| a.input == input));
        let inserted = insert_browser_pdf_pages(first, second, 0).unwrap().data;
        for bytes in [merged, inserted] {
            let out = Document::load_mem(&bytes).unwrap();
            let catalog = out.catalog().unwrap();
            assert!(!catalog.has(b"Perms"));
            let form = catalog
                .get_deref(b"AcroForm", &out)
                .unwrap()
                .as_dict()
                .unwrap();
            assert!(!form.has(b"XFA"));
            let fields = form.get_deref(b"Fields", &out).unwrap().as_array().unwrap();
            assert_eq!(fields.len(), 2);
            for field in fields {
                let d = out.get_dictionary(field.as_reference().unwrap()).unwrap();
                assert!(!d.has(b"V"));
                assert_eq!(d.get(b"FT").unwrap().as_name().unwrap(), b"Sig");
            }
        }
    }
}

#[test]
fn pure_xfa_cannot_silently_turn_into_a_blank_page() {
    let pure = form_with_signature_or_xfa(false, true, true);
    let cover = saved(create_test_document().0);
    for (a, b) in [(&pure, &cover), (&cover, &pure)] {
        assert!(merge_sources(
            &[(&a[..], a.len() as u64), (&b[..], b.len() as u64)],
            Vec::new()
        )
        .is_err());
        assert!(insert_browser_pdf_pages(a, b, 0).is_err());
    }
}

#[test]
fn deleting_the_only_signed_page_reports_primary_signature_loss() {
    let (mut doc, page1) = create_test_document();
    let pages_id = doc
        .catalog()
        .unwrap()
        .get(b"Pages")
        .unwrap()
        .as_reference()
        .unwrap();
    let page2 = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
    });
    let pages_dict = doc.get_dictionary_mut(pages_id).unwrap();
    pages_dict.set("Count", 2);
    pages_dict.set("Kids", vec![page1.into(), page2.into()]);
    let value = doc.add_object(dictionary! {
        "Type" => "Sig",
        "ByteRange" => vec![0.into(), 12.into(), 42.into(), 24.into()],
        "Contents" => Object::string_literal("test"),
    });
    let sig = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "P" => page1, "FT" => "Sig",
        "T" => Object::string_literal("Approval"), "V" => value,
        "Rect" => vec![0.into(), 0.into(), 100.into(), 30.into()],
    });
    doc.get_dictionary_mut(page1)
        .unwrap()
        .set("Annots", vec![sig.into()]);
    doc.catalog_mut()
        .unwrap()
        .set("AcroForm", dictionary! { "Fields" => vec![sig.into()], "SigFlags" => 3 });
    let signed = saved(doc);
    let sources = open_page_structure_sources([Ok((&signed[..], signed.len() as u64))]).unwrap();

    let drop_sig = edit_page_structure(PageStructureEdit::Delete(&[1]), &sources).unwrap();
    let mut drop_bytes = Vec::new();
    drop_sig.write(&sources, &mut drop_bytes).unwrap();
    assert!(!crate::conformance::document_is_signed(
        &Document::load_mem(&drop_bytes).unwrap()
    ));
    assert!(drop_sig.disabled_actions.contains(&DisabledAction {
        input: 0,
        action: FormAction::Signature,
    }));

    let keep_sig = edit_page_structure(PageStructureEdit::Delete(&[2]), &sources).unwrap();
    let mut keep_bytes = Vec::new();
    keep_sig.write(&sources, &mut keep_bytes).unwrap();
    assert!(crate::conformance::document_is_signed(
        &Document::load_mem(&keep_bytes).unwrap()
    ));
    assert!(!keep_sig
        .disabled_actions
        .iter()
        .any(|action| action.action == FormAction::Signature));

    // Single-input Extract keeps its prior behavior and does not emit FormAction::Signature.
    let extracted_unsigned = edit_page_structure(
        PageStructureEdit::Extract {
            pages: &[2],
            options: ExtractOptions::default(),
        },
        &sources,
    )
    .unwrap();
    assert!(!extracted_unsigned
        .disabled_actions
        .iter()
        .any(|action| action.action == FormAction::Signature));
}

#[test]
fn hide_actions_follow_local_names_in_chains_and_reject_unknown_targets() {
    let hide = dictionary! {"S" => "Hide", "T" => Object::string_literal("A"), "H" => false,
    "Next" => dictionary! {"S" => "Hide", "T" => vec![Object::string_literal("B"),Object::string_literal("A")]}};
    let source = form_with_button("", hide);
    let lost = button_actions(&source, &source, |pdf, host, other| {
        for (fields, suffix) in [(host, ""), (other, "+1")] {
            let a = form_button(pdf, fields)
                .get(b"A")
                .unwrap()
                .as_dict()
                .unwrap();
            assert_eq!(
                lopdf::decode_text_string(a.get(b"T").unwrap()).unwrap(),
                format!("A{suffix}")
            );
            assert!(!a.get(b"H").unwrap().as_bool().unwrap());
            let next = a.get(b"Next").unwrap().as_dict().unwrap();
            let targets = next.get(b"T").unwrap().as_array().unwrap();
            assert_eq!(
                targets
                    .iter()
                    .map(|v| lopdf::decode_text_string(v).unwrap())
                    .collect::<Vec<_>>(),
                [format!("B{suffix}"), format!("A{suffix}")]
            );
        }
    });
    assert!(lost.is_empty());
    let other = form_with_button(
        "X",
        dictionary! {"S" => "Hide", "T" => Object::string_literal("A")},
    );
    let lost = button_actions(&source, &other, |pdf, _, fields| {
        assert!(!form_button(pdf, fields).has(b"A"))
    });
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0].input, 1);
}

#[test]
fn reset_selects_every_widget_and_keystrokes_use_their_own_field() {
    let mut doc =
        Document::load_mem(&form_with_button("", dictionary! {"S" => "ResetForm"})).unwrap();
    let page = doc.get_pages()[&1];
    let widgets = doc
        .get_dictionary(page)
        .unwrap()
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    let k = |js: &str| dictionary! {"K" => dictionary! {"S" => "JavaScript", "JS" => Object::string_literal(js)}};
    let group = doc.add_object(
        dictionary! {"FT" => "Tx", "T" => Object::string_literal("A"),
        "Kids" => widgets[..2].to_vec(), "AA" => k(r#"event.value=getField("A").value;"#)},
    );
    for widget in &widgets[..2] {
        let field = doc
            .get_dictionary_mut(widget.as_reference().unwrap())
            .unwrap();
        for key in [b"T".as_slice(), b"FT", b"V"] {
            field.remove(key);
        }
        field.set("Parent", group);
    }
    let form = doc
        .catalog_mut()
        .unwrap()
        .get_mut(b"AcroForm")
        .unwrap()
        .as_dict_mut()
        .unwrap();
    form.set("Fields", vec![Object::Reference(group), widgets[2].clone()]);
    let source = saved(doc);
    let lost = button_actions(&source, &source, |pdf, host, other| {
        for (fields, suffix) in [(host, ""), (other, "+1")] {
            let a = form_button(pdf, fields)
                .get(b"A")
                .unwrap()
                .as_dict()
                .unwrap();
            let selected = a.get(b"Fields").unwrap().as_array().unwrap();
            assert!(selected
                .iter()
                .any(|v| lopdf::decode_text_string(v).ok() == Some(format!("A{suffix}"))));
            let widget = pdf
                .get_dictionary(fields[0].as_reference().unwrap())
                .unwrap();
            let parent = widget.get_deref(b"Parent", pdf).unwrap().as_dict().unwrap();
            let actions = parent.get(b"AA").unwrap().as_dict().unwrap();
            let script = actions
                .get(b"K")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"JS")
                .unwrap();
            assert_eq!(
                lopdf::decode_text_string(script).unwrap(),
                format!(r#"event.value=getField("A{suffix}").value;"#)
            );
        }
    });
    assert!(lost.is_empty());
}

#[test]
fn numeric_keystrokes_remain_active_on_text_widgets() {
    let bytes = form_with_button("", dictionary! {"S" => "ResetForm"});
    let mut doc = Document::load_mem(&bytes).unwrap();
    let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
    let field = page.get(b"Annots").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    let js = r#"AFNumber_Keystroke(2,0,0,0,"",true);"#;
    doc.get_dictionary_mut(field).unwrap().set(
        "AA",
        dictionary! {"K" => dictionary! {"S" => "JavaScript","JS" => Object::string_literal(js)}},
    );
    let source = saved(doc);
    let lost = button_actions(&source, &source, |pdf, first, second| {
        for widgets in [first, second] {
            let field = pdf
                .get_dictionary(widgets[0].as_reference().unwrap())
                .unwrap();
            assert!(field.has(b"AA"), "numeric filter disappeared");
        }
    });
    assert!(lost.is_empty());
}

#[test]
fn an_actionable_link_cannot_write_another_copy_or_import_form_data() {
    let action = dictionary! {
        "S" => "JavaScript", "JS" => Object::string_literal(r#"getField("A").value=77;"#),
        "Next" => dictionary! {"S" => "ImportData", "F" => Object::string_literal("data.fdf")},
    };
    let mut pdf = Document::load_mem(&form_with_button("", action)).unwrap();
    let page = pdf.get_dictionary(pdf.get_pages()[&1]).unwrap();
    let widgets = page.get(b"Annots").unwrap().as_array().unwrap().clone();
    let link = pdf.get_dictionary_mut(widgets[2].as_reference().unwrap()).unwrap();
    link.set("Subtype", "Link");
    for key in [b"T".as_slice(), b"FT", b"Ff"] {
        link.remove(key);
    }
    let form = pdf.catalog_mut().unwrap().get_mut(b"AcroForm").unwrap().as_dict_mut().unwrap();
    form.set("Fields", widgets[..2].to_vec());
    let input = saved(pdf);
    let lost = button_actions(&input, &input, |out, first, second| {
        for (page, suffix) in [(first, ""), (second, "+1")] {
            let a = form_button(out, page).get_deref(b"A", out).unwrap().as_dict().unwrap();
            assert_eq!(lopdf::decode_text_string(a.get(b"JS").unwrap()).unwrap(),
                format!(r#"getField("A{suffix}").value=77;"#));
            assert!(!a.has(b"Next"));
        }
    });
    assert_eq!(lost, [0, 1].map(|input| DisabledAction {input, action: FormAction::Import}));
}

#[test]
fn import_keeps_indirect_widgets_in_the_second_form() {
    let first = form_document("first");
    let mut pdf = Document::load_mem(&form_document("second")).unwrap();
    let id = pdf.get_dictionary(pdf.get_pages()[&1]).unwrap()
        .get(b"Annots").unwrap().as_array().unwrap()[0].as_reference().unwrap();
    for (key, name) in [("Subtype", "Widget"), ("FT", "Tx")] {
        let value = pdf.add_object(Object::Name(name.as_bytes().to_vec()));
        pdf.get_dictionary_mut(id).unwrap().set(key, value);
    }
    button_actions(&first, &saved(pdf), |out, _, other| {
        let form = out.catalog().unwrap().get_deref(b"AcroForm", out).unwrap().as_dict().unwrap();
        let fields = form.get_deref(b"Fields", out).unwrap().as_array().unwrap();
        assert!(fields.contains(&other[0]));
        assert_eq!(field_values(out), owned(&[("Answer", "first"), ("Answer+1", "second")]));
    });
}

#[test]
fn import_keeps_bookmarks_at_the_insertion_point() {
    let book = |titles: [&str; 2]| {
        let (mut pdf, _, one, two) = ws09_two_page_doc();
        let root = pdf.new_object_id();
        let first = pdf.new_object_id();
        let last = pdf.new_object_id();
        let dest = |page| vec![Object::Reference(page), Object::Name(b"Fit".to_vec())];
        pdf.set_object(first, dictionary! {"Title"=>Object::string_literal(titles[0]),
            "Parent"=>root, "Next"=>last, "Dest"=>dest(one)});
        pdf.set_object(last, dictionary! {"Title"=>Object::string_literal(titles[1]),
            "Parent"=>root, "Prev"=>first, "A"=>dictionary!{"S"=>"GoTo", "D"=>dest(two)}});
        pdf.set_object(root, dictionary! {"Type"=>"Outlines", "First"=>first, "Last"=>last, "Count"=>2});
        pdf.catalog_mut().unwrap().set("Outlines", root);
        saved(pdf)
    };
    let primary = book(["A", "B"]);
    let chapter = book(["C", "D"]);
    let selected = extract_browser_pdf_pages(&chapter, &[2]).unwrap().data;
    for (input, titles) in [(&chapter, vec!["C", "D"]), (&selected, vec!["D"])] {
        for after in 0..=2 {
            let bytes = insert_browser_pdf_pages(&primary, input, after).unwrap().data;
            let out = Document::load_mem(&bytes).unwrap();
            let root = out.catalog().unwrap().get_deref(b"Outlines", &out).unwrap().as_dict().unwrap();
            let mut next = root.get(b"First").ok();
            let mut expected = vec!["A", "B"];
            expected.splice(after as usize..after as usize, titles.iter().copied());
            for (title, page) in expected.into_iter().zip(out.get_pages().into_values()) {
                let node = out.get_dictionary(next.unwrap().as_reference().unwrap()).unwrap();
                assert_eq!(node.get(b"Title").unwrap().as_str().unwrap(), title.as_bytes());
                let dest = node.get(b"Dest").unwrap_or_else(|_| node.get_deref(b"A", &out)
                    .unwrap().as_dict().unwrap().get(b"D").unwrap());
                assert_eq!(dest.as_array().unwrap()[0], Object::Reference(page));
                next = node.get(b"Next").ok();
            }
            assert!(next.is_none());
        }
    }
}

#[test]
fn import_keeps_a_loss_notice_for_a_widget_missing_from_its_parents_kids() {
    let mut pdf = Document::load_mem(&form_document("orphan")).unwrap();
    let id = pdf.get_dictionary(pdf.get_pages()[&1]).unwrap()
        .get(b"Annots").unwrap().as_array().unwrap()[0].as_reference().unwrap();
    let parent = pdf.add_object(dictionary! {"FT"=>"Tx", "T"=>Object::string_literal("Group"),
        "Kids"=>Vec::<Object>::new()});
    pdf.get_dictionary_mut(id).unwrap().set("Parent", parent);
    let first = saved(create_test_document().0);
    let second = saved(pdf);
    let sources = [&first, &second].map(|bytes| SourcePdf::open(bytes.as_slice(), bytes.len() as u64).unwrap());
    for edit in [PageStructureEdit::Merge, PageStructureEdit::Insert { after_page: 0 }] {
        let subset = edit_page_structure(edit, &sources).unwrap();
        assert!(subset.disabled_actions.iter().any(|loss|
            loss.input == 1 && serde_json::to_value(loss.action).unwrap() == "field"));
    }
}

#[test]
fn import_keeps_quiet_about_an_already_detached_widget() {
    let mut pdf = Document::load_mem(&form_document("detached")).unwrap();
    pdf.catalog_mut().unwrap().remove(b"AcroForm");
    let first = saved(pdf);
    let second = saved(create_test_document().0);
    let sources = [&first, &second].map(|bytes| SourcePdf::open(bytes.as_slice(), bytes.len() as u64).unwrap());
    for edit in [PageStructureEdit::Merge, PageStructureEdit::Insert { after_page: 1 }] {
        let subset = edit_page_structure(edit, &sources).unwrap();
        assert!(!subset.disabled_actions.iter().any(|loss| loss.action == FormAction::Field));
    }
}

#[test]
fn insert_outline_ignores_a_missing_colour_on_a_discarded_leaf() {
    let (mut pdf, _) = create_outline_fixture();
    let root = pdf.catalog().unwrap().get(b"Outlines").unwrap().as_reference().unwrap();
    let first = pdf.get_dictionary(root).unwrap().get(b"First").unwrap().as_reference().unwrap();
    let unused = pdf.add_object(dictionary! {"Title"=>Object::string_literal("Unused"),
        "Parent"=>root, "Next"=>first, "C"=>Object::Reference((9999,0))});
    pdf.get_dictionary_mut(root).unwrap().set("First", unused);
    pdf.get_dictionary_mut(first).unwrap().set("Prev", unused);
    let out = insert_browser_pdf_pages(&saved(create_test_document().0), &saved(pdf), 1).unwrap();
    let pdf = Document::load_mem(&out.data).unwrap();
    let root = pdf.catalog().unwrap().get_deref(b"Outlines", &pdf).unwrap().as_dict().unwrap();
    assert_eq!(root.get(b"First").unwrap(), root.get(b"Last").unwrap());
    let kept = root.get_deref(b"First", &pdf).unwrap().as_dict().unwrap();
    assert_eq!(lopdf::decode_text_string(kept.get(b"Title").unwrap()).unwrap(), "Parent");
    assert!(kept.has(b"First"));
}

#[test]
fn insert_outline_places_the_chapter_between_children_of_the_same_heading() {
    let (mut pdf, catalog, a, b) = ws09_two_page_doc();
    let root = pdf.new_object_id();
    let book = pdf.new_object_id();
    let first = pdf.new_object_id();
    let last = pdf.new_object_id();
    pdf.set_object(root, dictionary! {"Type"=>"Outlines", "First"=>book, "Last"=>book, "Count"=>3});
    pdf.set_object(book, dictionary! {"Title"=>Object::string_literal("Book"), "Parent"=>root,
        "First"=>first, "Last"=>last, "Count"=>2});
    pdf.set_object(first, dictionary! {"Title"=>Object::string_literal("A"), "Parent"=>book,
        "Next"=>last, "Dest"=>vec![a.into(), Object::Name(b"Fit".to_vec())]});
    pdf.set_object(last, dictionary! {"Title"=>Object::string_literal("B"), "Parent"=>book,
        "Prev"=>first, "Dest"=>vec![b.into(), Object::Name(b"Fit".to_vec())]});
    pdf.get_dictionary_mut(catalog).unwrap().set("Outlines", root);
    let check = |pdf: &Document, titles: &[&str], skip: usize| {
        let out = insert_browser_pdf_pages(&saved(pdf.clone()), &saved(create_outline_fixture().0), 1).unwrap();
        let pdf = Document::load_mem(&out.data).unwrap();
        let root = pdf.catalog().unwrap().get_deref(b"Outlines", &pdf).unwrap().as_dict().unwrap();
        assert_eq!(root.get(b"First").unwrap(), root.get(b"Last").unwrap());
        let book = root.get_deref(b"First", &pdf).unwrap().as_dict().unwrap();
        let mut next = book.get(b"First").ok();
        for (title, page) in titles.iter().copied().zip(pdf.get_pages().into_values().skip(skip)) {
            let item = pdf.get_dictionary(next.unwrap().as_reference().unwrap()).unwrap();
            assert_eq!(item.get(b"Parent").unwrap(), root.get(b"First").unwrap());
            assert_eq!(lopdf::decode_text_string(item.get(b"Title").unwrap()).unwrap(), title);
            assert_eq!(item.get(b"Dest").unwrap().as_array().unwrap()[0], Object::Reference(page));
            if title == "Parent" { assert!(item.has(b"First")); }
            next = item.get(b"Next").ok();
        }
        assert!(next.is_none());
    };
    check(&pdf, &["A", "Parent", "B"], 0);

    // The heading itself opens page one. Insert before its only child.
    let heading = pdf.get_dictionary_mut(book).unwrap();
    heading.set("Dest", vec![Object::Reference(a), Object::Name(b"Fit".to_vec())]);
    heading.set("First", last);
    heading.set("Count", 1);
    pdf.get_dictionary_mut(last).unwrap().remove(b"Prev");
    pdf.get_dictionary_mut(root).unwrap().set("Count", 2);
    check(&pdf, &["Parent", "B"], 1);
}

fn run_attached_files(bytes: &[u8], pages: &[u32]) -> (serde_json::Value, Vec<u8>) {
    let host = crate::file_request_tests::MemoryHost::new(vec![bytes.to_vec()]);
    let request = FileRequest {
        operation: FileOperation::AttachedFiles, source_count: 1, after_page: 0, pages, payload: b"",
    };
    let report = FileRequestRunner::new(host.clone()).execute(request).unwrap();
    (serde_json::from_slice(&report.data).unwrap(), host.sink_bytes())
}

#[test]
fn a_paper_clip_and_a_link_to_an_embedded_file_open_the_listed_file() {
    let clip = |file: Object| dictionary! {
        "Type" => "Annot", "Subtype" => "FileAttachment", "FS" => file,
        "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
    };
    let link = |target: Dictionary| dictionary! {
        "Type" => "Annot", "Subtype" => "Link", "A" => dictionary! {"S" => "GoToE", "T" => target},
        "Rect" => vec![50.into(), 10.into(), 70.into(), 30.into()],
    };
    let child = |name: &str| dictionary! {"R" => "C", "N" => lopdf::text_string(name)};
    let place = |document: &mut Document, annots: Vec<Object>| {
        let page = document.get_pages()[&1];
        document.get_dictionary_mut(page).unwrap().set("Annots", annots);
    };
    let specification = |document: &mut Document, name: &str, contents: &str| {
        let stream = Stream::new(dictionary! {}, contents.as_bytes().to_vec());
        let stream = document.add_object(stream);
        document.add_object(dictionary! {
            "Type" => "Filespec", "UF" => lopdf::text_string(name), "EF" => dictionary! {"F" => stream},
        })
    };

    // The clip alone holds its file. Another names a file elsewhere.
    let mut document = create_test_document().0;
    let file = specification(&mut document, "clip.txt", "clip");
    let id = document.add_object(clip(file.into()));
    let away = clip(Object::string_literal("elsewhere.txt"));
    place(&mut document, vec![id.into(), clip(file.into()).into(), away.into()]);
    let bytes = saved(document);
    let (list, _) = run_attached_files(&bytes, &[]);
    let links = [format!("{}R", id.0), "inline_1_1".to_owned()];
    assert_eq!(list, serde_json::json!({"damaged": false, "files": [
        {"name": "clip.txt", "size": null, "links": links},
    ]}));
    assert_eq!(run_attached_files(&bytes, &[1]).1, b"clip");

    // The document lists the clip's file too, and a link opens the other one.
    let mut document = with_attachments(&[("a", "a.txt", "1"), ("b", "b.txt", "2")]);
    let listed = document.objects.iter().find_map(|(&id, object)| {
        let name = object.as_dict().ok()?.get(b"UF").ok()?;
        (lopdf::decode_text_string(name).unwrap() == "b.txt").then_some(id)
    }).unwrap();
    let id = document.add_object(clip(listed.into()));
    let mut outside = link(child("a"));
    let action = outside.get_mut(b"A").unwrap().as_dict_mut().unwrap();
    action.set("F", Object::string_literal("other.pdf"));
    let mut deeper = child("a");
    deeper.set("T", child("b"));
    let links = [link(child("a")), link(child("none")), outside, link(deeper)];
    let links = links.map(|link| Object::Reference(document.add_object(link)));
    let first = links[0].as_reference().unwrap();
    place(&mut document, [vec![id.into()], links.to_vec()].concat());
    assert_eq!(run_attached_files(&saved(document), &[]).0, serde_json::json!({
        "damaged": false, "files": [
            {"name": "a.txt", "size": null, "links": [format!("{}R", first.0)]},
            {"name": "b.txt", "size": null, "links": [format!("{}R", id.0)]},
        ],
    }));

    // A damaged clip is reported and costs the others nothing.
    let mut document = with_attachments(&[("a", "a.txt", "1")]);
    let file = specification(&mut document, "clip.txt", "clip");
    let lost = dictionary! {"UF" => "lost.txt", "EF" => dictionary! {"F" => Object::Reference((900, 0))}};
    place(&mut document, vec![clip(lost.into()).into(), clip(file.into()).into()]);
    let bytes = saved(document);
    let (list, _) = run_attached_files(&bytes, &[]);
    assert_eq!(list["damaged"], true);
    let names: Vec<_> = list["files"].as_array().unwrap().iter().map(|file| &file["name"]).collect();
    assert_eq!(names, ["a.txt", "clip.txt"]);
    assert_eq!(run_attached_files(&bytes, &[1]).1, b"1");
    assert_eq!(run_attached_files(&bytes, &[1, 2]).1, b"1clip");
}

#[test]
fn attached_files_are_listed_and_written_whatever_their_encoding() {
    let (plain, large) = ("plain".to_owned(), "large ".repeat(1 << 20));
    let mut document = with_attachments(&[
        ("a", "plain.txt", &plain), ("b", "large.txt", &large), ("c", "hex.txt", "6869>"),
        ("d", "broken.txt", &large), ("e", "empty.txt", ""),
    ]);
    let specs: Vec<_> = document.objects.iter().filter_map(|(&id, object)| {
        let file = object.as_dict().ok()?;
        let stream = file.get(b"EF").ok()?.as_dict().unwrap().get(b"F").unwrap();
        let name = lopdf::decode_text_string(file.get(b"UF").unwrap()).unwrap();
        Some((name, id, stream.as_reference().unwrap()))
    }).collect();
    for (name, spec, stream) in specs {
        let stream = document.get_object_mut(stream).unwrap().as_stream_mut().unwrap();
        match name.as_str() {
            "large.txt" | "broken.txt" => stream.compress().unwrap(),
            "hex.txt" => stream.dict.set("Filter", "ASCIIHexDecode"),
            _ => stream.dict.set("Params", dictionary! {"Size" => 5}),
        }
        if name == "broken.txt" {
            let half = stream.content.len() / 2;
            stream.set_content(stream.content[..half].to_vec());
        }
        // An invoice also names its file here. It is the same file.
        if name == "plain.txt" {
            document.catalog_mut().unwrap().set("AF", vec![Object::Reference(spec)]);
        }
    }
    let bytes = saved(document);
    let run = |pages: &[u32]| run_attached_files(&bytes, pages);
    let (list, _) = run(&[]);
    assert_eq!(list["damaged"], false);
    let names: Vec<_> = list["files"].as_array().unwrap().iter()
        .map(|file| file["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["plain.txt", "large.txt", "hex.txt", "broken.txt", "empty.txt"]);
    assert_eq!(list["files"][0]["size"], 5);
    let (parts, written) = run(&[4, 1, 2, 3, 5]);
    let content = |at: usize| {
        let start = parts[at]["offset"].as_u64()? as usize;
        let end = start + parts[at]["length"].as_u64()? as usize;
        Some(std::str::from_utf8(&written[start..end]).unwrap())
    };
    let expected = [None, Some(plain.as_str()), Some(large.as_str()), Some("hi"), Some("")];
    assert_eq!([0, 1, 2, 3, 4].map(content), expected);
}
