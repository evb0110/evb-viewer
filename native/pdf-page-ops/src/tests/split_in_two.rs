// These fixtures use the same shared split graph as Scan Cleanup.
fn in_two_test_plan() -> SplitPagesFile {
    let mut plan = parse_split_pages(br#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":100},"sourceClipRect":{"x":0,"y":0,"width":100,"height":100}},{"cropRect":{"x":100,"y":0,"width":100,"height":100},"sourceClipRect":{"x":100,"y":0,"width":100,"height":100}}]}]}"#).unwrap();
    plan.page_operation = true;
    plan
}

#[test]
fn in_two_detaches_signature_before_appearance_and_preserves_xfa_fallback() {
    let (mut doc, page) = create_test_document();
    let signature = doc.add_object(dictionary! { "Type" => "Sig", "ByteRange" => vec![0.into(), 1.into(), 2.into(), 3.into()], "Contents" => Object::string_literal("signature") });
    let signature_widget = doc.add_object(dictionary! {
        "Subtype" => "Widget", "FT" => "Sig", "T" => Object::string_literal("sign"),
        "Rect" => vec![0.into(), 0.into(), 0.into(), 0.into()], "V" => signature,
        "AP" => dictionary! {"N" => Object::Null}, "P" => page,
    });
    let text_widget = doc.add_object(dictionary! {
        "Subtype" => "Widget", "FT" => "Tx", "T" => Object::string_literal("text"),
        "Rect" => vec![50.into(), 20.into(), 150.into(), 40.into()],
        "V" => Object::string_literal("answer"), "P" => page,
    });
    let form = doc.add_object(dictionary! {
        "XFA" => Object::string_literal("<xdp/>"),
        "Fields" => vec![Object::Reference(signature_widget), Object::Reference(text_widget)],
    });
    let root = doc.root_id().unwrap();
    doc.get_dictionary_mut(root).unwrap().set("AcroForm", form);
    doc.get_dictionary_mut(root).unwrap().set("Perms", dictionary! {"DocMDP" => signature});
    doc.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(signature_widget), Object::Reference(text_widget)]);
    let source = save_document_to_bytes(&mut doc).unwrap();
    let pdf = SourcePdf::open_plaintext(source.as_slice(), source.len() as u64).unwrap();
    let (_, _, bytes) = crate::split_output::write_split_pages_full(pdf, &in_two_test_plan(), Vec::new()).unwrap();
    let saved = Document::load_mem(&bytes).unwrap();
    assert!(!crate::conformance::document_is_signed(&saved));
    assert!(!catalog(&saved).has(b"Perms"));
    assert!(crate::conformance::catalog_xfa_form(&saved).is_none());
    assert!(saved.objects.values().any(|obj| obj.as_dict().is_ok_and(|dict|
        dict.get(b"V").and_then(Object::as_str).ok() == Some(b"answer"))));

    doc.get_dictionary_mut(root).unwrap().set("NeedsRendering", true);
    let bytes = save_document_to_bytes(&mut doc).unwrap();
    let pdf = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
    let (_, _, bytes) = crate::split_output::write_split_pages_full(pdf, &in_two_test_plan(), Vec::new()).unwrap();
    let saved = Document::load_mem(&bytes).unwrap();
    assert!(crate::conformance::catalog_xfa_form(&saved).is_none());
    doc.get_dictionary_mut(form).unwrap().set("Fields", Vec::<Object>::new());
    let bytes = save_document_to_bytes(&mut doc).unwrap();
    let pdf = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
    let error = crate::split_output::write_split_pages_full(pdf, &in_two_test_plan(), Vec::new()).unwrap_err();
    assert!(error.to_string().contains("requires XFA rendering and has no reliable AcroForm fallback"));
}
