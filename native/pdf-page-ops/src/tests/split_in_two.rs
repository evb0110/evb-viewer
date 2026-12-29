// These fixtures use the same shared split graph as Scan Cleanup.
fn in_two_test_plan() -> SplitPagesFile {
    let mut plan = parse_split_pages(br#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":100,"height":100},"sourceClipRect":{"x":0,"y":0,"width":100,"height":100}},{"cropRect":{"x":100,"y":0,"width":100,"height":100},"sourceClipRect":{"x":100,"y":0,"width":100,"height":100}}]}]}"#).unwrap();
    plan.catalog = SplitCatalog::Halves;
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
    let tags=doc.add_object(dictionary! {"Type"=>"StructTreeRoot","K"=>Vec::<Object>::new()});
    doc.get_dictionary_mut(root).unwrap().set("StructTreeRoot", tags);
    doc.get_dictionary_mut(root).unwrap().set("MarkInfo", dictionary! {"Marked"=>true});
    doc.get_dictionary_mut(page).unwrap().set("StructParents",0);
    doc.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(signature_widget), Object::Reference(text_widget)]);
    let source = save_document_to_bytes(&mut doc).unwrap();
    let pdf = SourcePdf::open_plaintext(source.as_slice(), source.len() as u64).unwrap();
    let (_, report, bytes) = crate::split_output::write_split_pages_full(pdf, &in_two_test_plan(), Vec::new(), &mut |_,_| Ok(())).unwrap();
    let saved = Document::load_mem(&bytes).unwrap();
    assert_eq!(report, [crate::page_structure_edit::FormAction::Xfa, crate::page_structure_edit::FormAction::Signature, crate::page_structure_edit::FormAction::Tags]);
    assert!(!catalog(&saved).has(b"StructTreeRoot"));
    assert!(!crate::conformance::document_is_signed(&saved));
    assert!(!catalog(&saved).has(b"Perms"));
    assert!(crate::conformance::catalog_xfa_form(&saved).is_none());
    assert!(saved.objects.values().any(|obj| obj.as_dict().is_ok_and(|dict|
        dict.get(b"V").and_then(Object::as_str).ok() == Some(b"answer"))));
    let mut pdf = SourcePdf::open_append_base(source.as_slice(), source.len() as u64).unwrap();
    let mut inc = pdf.take_append_base().unwrap();
    // An appended revision would keep the signature in its base.
    assert!(split_pages_incremental(&mut inc, Some(&pdf as StructuralSource), &in_two_test_plan(), &mut |_, _| Ok(())).unwrap().is_none());

    doc.get_dictionary_mut(form).unwrap().set("Fields", Vec::<Object>::new());
    let bytes = save_document_to_bytes(&mut doc).unwrap();
    let pdf = SourcePdf::open_plaintext(bytes.as_slice(), bytes.len() as u64).unwrap();
    let error = crate::split_output::write_split_pages_full(pdf, &in_two_test_plan(), Vec::new(), &mut |_, _| Ok(())).unwrap_err();
    assert!(error.to_string().contains("requires XFA rendering and has no reliable AcroForm fallback"));
}

#[test]
fn in_two_preserves_whole_page_and_crossing_marks_in_both_writers() {
    let (mut doc, first) = create_test_document();
    let parent = doc.get_dictionary(first).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
    let contents = doc.add_object(Stream::new(dictionary! {}, b"0 0 m 30 30 l S".to_vec()));
    let second = doc.add_object(dictionary! {"Type" => "Page", "Parent" => parent, "Contents" => contents});
    doc.get_dictionary_mut(parent).unwrap().set("Kids", vec![Object::Reference(first), Object::Reference(second)]);
    doc.get_dictionary_mut(parent).unwrap().set("Count", 2);
    let note = doc.add_object(dictionary! {"Type"=>"Annot", "Subtype"=>"Text", "Rect"=>vec![90.into(),40.into(),110.into(),60.into()], "P"=>first, "Contents"=>Object::string_literal("note")});
    let reply = doc.add_object(dictionary! {"Type"=>"Annot", "Subtype"=>"Text", "Rect"=>vec![20.into(),20.into(),30.into(),30.into()], "P"=>first, "IRT"=>note, "Contents"=>Object::string_literal("reply")});
    let highlight = doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Highlight","Rect"=>vec![80.into(),10.into(),120.into(),30.into()],"QuadPoints"=>vec![80.into(),30.into(),120.into(),30.into(),80.into(),10.into(),120.into(),10.into()]});
    let field = doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Widget","FT"=>"Tx","T"=>Object::string_literal("one"),"Rect"=>vec![80.into(),70.into(),120.into(),90.into()],"V"=>Object::string_literal("answer"),"P"=>first});
    let link=doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Link","Rect"=>vec![90.into(),0.into(),110.into(),10.into()],
        "A"=>dictionary! {"S"=>"GoTo","D"=>vec![Object::Reference(first),"XYZ".into(),150.into(),50.into(),Object::Null],
            "Next"=>dictionary! {"S"=>"URI","URI"=>Object::string_literal("https://example.invalid/")}}});
    doc.get_dictionary_mut(first).unwrap().set("Annots", vec![Object::Reference(note), Object::Reference(reply),Object::Reference(highlight),Object::Reference(field),Object::Reference(link)]);
    doc.get_dictionary_mut(first).unwrap().set("TrimBox", vec![50.into(),10.into(),150.into(),90.into()]);
    let kept_note = doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Text","Rect"=>vec![30.into(),30.into(),45.into(),45.into()],"P"=>second,"Contents"=>Object::string_literal("kept")});
    let kept_link=doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Link","P"=>second,"Rect"=>vec![10.into(),10.into(),40.into(),20.into()],
        "Dest"=>vec![Object::Reference(first),"XYZ".into(),150.into(),50.into(),Object::Null]});
    let alias=doc.add_object(Object::Reference(kept_link));
    let annots = doc.add_object(vec![Object::Reference(kept_note),Object::Reference(alias)]);
    let kept = doc.get_dictionary_mut(second).unwrap();
    kept.set("Annots", annots);
    kept.set("MediaBox",vec![(-10).into(),(-20).into(),210.into(),120.into()]);
    kept.set("CropBox",vec![0.into(),0.into(),200.into(),100.into()]);
    kept.set("TrimBox",vec![10.into(),10.into(),190.into(),90.into()]);
    kept.set("BleedBox",vec![5.into(),5.into(),195.into(),95.into()]);
    kept.set("ArtBox",vec![20.into(),20.into(),180.into(),80.into()]);
    kept.set("UserUnit",2);
    kept.set("Rotate",90);
    let root=doc.root_id().unwrap();
    doc.get_dictionary_mut(root).unwrap().set("AcroForm",dictionary! {"Fields"=>vec![Object::Reference(field)]});
    let mut plan = in_two_test_plan();
    let one = parse_split_pages(br#"{"pages":[{"sourcePageIndex":1,"rotationQuarterTurns":0,"wholePage":true,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":100}}]}]}"#).unwrap();
    plan.pages.extend(one.pages);
    let input=save_document_to_bytes(&mut doc).unwrap();
    let pdf=SourcePdf::open_plaintext(input.as_slice(),input.len() as u64).unwrap();
    let (_,_,full)=crate::split_output::write_split_pages_full(pdf,&plan,Vec::new(), &mut |_, _| Ok(())).unwrap();
    let mut pdf=SourcePdf::open_append_base(input.as_slice(),input.len() as u64).unwrap();
    let mut inc=pdf.take_append_base().unwrap();
    assert!(split_pages_incremental(&mut inc,Some(&pdf as StructuralSource),&plan, &mut |_, _| Ok(())).unwrap().is_some());
    let revision=build_incremental_revision(&mut inc).unwrap();
    let mut appended=input.clone();
    appended.extend_from_slice(&revision);
    for bytes in [full,appended] {
        let saved=Document::load_mem(&bytes).unwrap();
        let pages=saved.get_pages();
        assert_eq!(pages.len(),3);
        assert_eq!(pages[&3],second);
        for key in ["Contents","MediaBox","CropBox","TrimBox","BleedBox","ArtBox","UserUnit","Rotate"] {
            assert_eq!(saved.get_dictionary(second).unwrap().get(key.as_bytes()).unwrap(),doc.get_dictionary(second).unwrap().get(key.as_bytes()).unwrap(),"{key}");
        }
        assert_eq!(saved.get_dictionary(kept_note).unwrap(),doc.get_dictionary(kept_note).unwrap());
        assert_eq!(saved.get_dictionary(kept_link).unwrap().get(b"Dest").unwrap().as_array().unwrap()[0].as_reference().unwrap(),pages[&2]);
        let left=source_annotation_entries(&saved,pages[&1]).unwrap();
        let right=source_annotation_entries(&saved,pages[&2]).unwrap();
        assert_eq!(left.len(),3);
        assert_eq!(right.len(),5);
        let on_page=|items:&[Object],kind:&[u8]| items.iter().filter_map(|item| item.as_reference().ok())
            .find(|&id| saved.get_dictionary(id).unwrap().get(b"Subtype").and_then(Object::as_name).ok()==Some(kind)).unwrap();
        for items in [&left,&right] {
            let link=saved.get_dictionary(on_page(items,b"Link")).unwrap();
            let action=saved.resolved(link.get(b"A").unwrap()).unwrap().as_dict().unwrap();
            let dest=saved.resolved(action.get(b"D").unwrap()).unwrap().as_array().unwrap();
            assert_eq!(dest[0].as_reference().unwrap(),pages[&2]);
            let next=saved.resolved(action.get(b"Next").unwrap()).unwrap().as_dict().unwrap();
            assert_eq!(next.get(b"S").unwrap().as_name().unwrap(),b"URI");
        }
        let left_field=on_page(&left,b"Widget");
        let right_field=on_page(&right,b"Widget");
        let field_id=saved.get_dictionary(left_field).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
        assert_eq!(saved.get_dictionary(right_field).unwrap().get(b"Parent").unwrap().as_reference().unwrap(),field_id);
        assert_eq!(saved.get_dictionary(field_id).unwrap().get(b"V").unwrap().as_str().unwrap(),b"answer");
        let first_trim=parse_rect(saved.get_dictionary(pages[&1]).unwrap().get(b"TrimBox").unwrap()).unwrap();
        let second_trim=parse_rect(saved.get_dictionary(pages[&2]).unwrap().get(b"TrimBox").unwrap()).unwrap();
        assert_eq!((first_trim.x1,first_trim.x2),(50.0,100.0));
        assert_eq!((second_trim.x1,second_trim.x2),(100.0,150.0));
    }
}

#[test]
fn in_two_cuts_as_the_reader_sees_the_turned_page() {
    let (mut doc, page) = create_test_document();
    for (rotation, direction, first) in [
        (0, "ltr", [0, 0, 100, 100]),
        (0, "rtl", [100, 0, 200, 100]),
        (0, "ttb", [0, 50, 200, 100]),
        (90, "ltr", [0, 0, 200, 50]),
        (90, "ttb", [0, 0, 100, 100]),
        (180, "ltr", [100, 0, 200, 100]),
        (180, "ttb", [0, 0, 200, 50]),
        (270, "ltr", [0, 50, 200, 100]),
        (270, "rtl", [0, 0, 200, 50]),
        (270, "ttb", [100, 0, 200, 100]),
    ] {
        doc.get_dictionary_mut(page).unwrap().set("Rotate", rotation);
        let bytes = save_document_to_bytes(&mut doc).unwrap();
        let mut sink = Vec::new();
        let request = format!(r#"{{"pages":[0],"direction":"{direction}"}}"#);
        split_pages_in_two_to_sink(bytes.as_slice(), bytes.len() as u64, request.as_bytes(), &mut sink,
            |_, _| Ok(()), |_| panic!("small split must not append")).unwrap();
        let saved = Document::load_mem(&sink).unwrap();
        let view = resolve_page_view(&saved, saved.get_pages()[&1]).unwrap();
        assert_eq!([view.x1, view.y1, view.x2, view.y2], first.map(f64::from), "{rotation} {direction}");
    }
}

#[test]
fn in_two_honors_cancellation_before_emitting_a_split_book() {
    let (mut doc, first)=create_test_document();
    let parent=doc.get_dictionary(first).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
    let second=doc.add_object(dictionary! {"Type"=>"Page","Parent"=>parent});
    doc.get_dictionary_mut(parent).unwrap().set("Kids",vec![Object::Reference(first),Object::Reference(second)]);
    doc.get_dictionary_mut(parent).unwrap().set("Count",2);
    let bytes=save_document_to_bytes(&mut doc).unwrap();
    let mut sink=Vec::new();
    let mut calls=Vec::new();
    let result=split_pages_in_two_to_sink(bytes.as_slice(),bytes.len() as u64,
        br#"{"pages":[0,1],"direction":"ttb"}"#,&mut sink,
        |done,total| { calls.push((done,total)); if done==1 {Err("cancelled".into())}else{Ok(())} },
        |_| panic!("small split must not append"));
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    assert!(sink.is_empty());
    assert_eq!(calls,vec![(0,2),(1,2)]);
}
