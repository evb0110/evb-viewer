#[test]
fn deleting_an_unrelated_field_keeps_reset_for_a_separate_widget() {
    for indirect in [false, true] {
        let (mut doc, parent, live, gone) = subset_family();
        let page = doc.get_pages()[&1];
        if indirect {
            let subtype = doc.add_object(Object::Name(b"Widget".to_vec()));
            doc.get_dictionary_mut(live)
                .unwrap()
                .set("Subtype", subtype);
        }
        let field = doc.get_dictionary_mut(parent).unwrap();
        field.set("Kids", vec![Object::Reference(live)]);
        field.set("V", Object::string_literal("edited"));
        field.set("DV", Object::string_literal("initial"));
        let other = doc.get_dictionary_mut(gone).unwrap();
        other.remove(b"Parent");
        other.set("T", Object::string_literal("other"));
        other.set("FT", "Tx");
        let resources = doc
            .get_dictionary(page)
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .clone();
        doc.catalog_mut().unwrap().set(
            "AcroForm",
            dictionary! {
                "Fields" => vec![Object::Reference(parent), Object::Reference(gone)],
                "DR" => resources, "DA" => Object::string_literal("/F1 11 Tf 0 g"),
            },
        );
        let link = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Link", "P" => page,
            "Rect" => vec![20.into(), 20.into(), 30.into(), 30.into()],
            "A" => dictionary! { "S" => "ResetForm", "Fields" => vec![Object::string_literal("group")] },
        });
        doc.get_dictionary_mut(page).unwrap().set(
            "Annots",
            vec![Object::Reference(live), Object::Reference(link)],
        );
        let bytes = ws09_save(&mut doc);
        let sources = [SourcePdf::open(bytes.as_slice(), bytes.len() as u64).unwrap()];
        for operation in [
            PageStructureEdit::Delete(&[2]),
            PageStructureEdit::extract(&[1]),
        ] {
            let subset = edit_page_structure(operation, &sources).unwrap();
            assert!(
                subset.disabled_actions.is_empty(),
                "indirect subtype: {indirect}"
            );
            let out = Document::load_mem(&subset.write(&sources, Vec::new()).unwrap()).unwrap();
            assert_eq!(field_values(&out), owned(&[("group", "edited")]));
            let default = subset_group(&out).get(b"DV").unwrap();
            assert_eq!(pdf_string_to_text(default).as_deref(), Some("initial"));
            let page = out.get_dictionary(out.get_pages()[&1]).unwrap();
            let annotations = page.get_deref(b"Annots", &out).unwrap().as_array().unwrap();
            let link = out.resolved(&annotations[1]).unwrap().as_dict().unwrap();
            let action = link.get_deref(b"A", &out).unwrap().as_dict().unwrap();
            assert_eq!(action.get(b"S").unwrap().as_name().unwrap(), b"ResetForm");
            let targets = action
                .get_deref(b"Fields", &out)
                .unwrap()
                .as_array()
                .unwrap();
            assert_eq!(targets.len(), 1);
            assert_eq!(pdf_string_to_text(&targets[0]).as_deref(), Some("group"));
        }
    }
}
