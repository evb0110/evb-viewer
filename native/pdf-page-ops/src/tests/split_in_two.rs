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
    let tags=doc.add_object(dictionary! {"Type"=>"StructTreeRoot","K"=>Vec::<Object>::new()});
    doc.get_dictionary_mut(root).unwrap().set("StructTreeRoot", tags);
    doc.get_dictionary_mut(root).unwrap().set("MarkInfo", dictionary! {"Marked"=>true});
    doc.get_dictionary_mut(page).unwrap().set("StructParents",0);
    doc.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(signature_widget), Object::Reference(text_widget)]);
    let source = save_document_to_bytes(&mut doc).unwrap();
    let pdf = SourcePdf::open_plaintext(source.as_slice(), source.len() as u64).unwrap();
    let (_, report, bytes) = crate::split_output::write_split_pages_full_report(pdf, &in_two_test_plan(), Vec::new(), &mut |_,_| Ok(())).unwrap();
    let saved = Document::load_mem(&bytes).unwrap();
    assert!(report.accessibility_tags_removed && report.signatures_detached && report.xfa_dropped);
    assert!(!catalog(&saved).has(b"StructTreeRoot"));
    assert!(!crate::conformance::document_is_signed(&saved));
    assert!(!catalog(&saved).has(b"Perms"));
    assert!(crate::conformance::catalog_xfa_form(&saved).is_none());
    assert!(saved.objects.values().any(|obj| obj.as_dict().is_ok_and(|dict|
        dict.get(b"V").and_then(Object::as_str).ok() == Some(b"answer"))));
    let mut pdf=SourcePdf::open_append_base(source.as_slice(),source.len() as u64).unwrap();
    let mut inc=pdf.take_append_base().unwrap();
    let report=crate::split_pages::split_pages_incremental_report(&mut inc,Some(&pdf as StructuralSource),&in_two_test_plan(),&mut |_,_|Ok(())).unwrap().unwrap();
    assert!(report.accessibility_tags_removed && report.signatures_detached && report.xfa_dropped);
    let revision=build_incremental_revision(&mut inc).unwrap();
    let mut appended=source.clone();appended.extend_from_slice(&revision);
    let saved=Document::load_mem(&appended).unwrap();
    assert!(!catalog(&saved).has(b"StructTreeRoot"));
    assert!(!catalog(&saved).has(b"Perms"));
    assert!(crate::conformance::catalog_xfa_form(&saved).is_none());
    assert!(!crate::conformance::pdf_conformance_facts_from_source(&appended.as_slice(),appended.len() as u64,false).unwrap().is_signed);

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
    let (_,_,full)=crate::split_output::write_split_pages_full(pdf,&plan,Vec::new()).unwrap();
    let mut pdf=SourcePdf::open_append_base(input.as_slice(),input.len() as u64).unwrap();
    let mut inc=pdf.take_append_base().unwrap();
    assert!(split_pages_incremental(&mut inc,Some(&pdf as StructuralSource),&plan).unwrap());
    let revision=build_incremental_revision(&mut inc).unwrap();
    let mut appended=input.clone();
    appended.extend_from_slice(&revision);
    for bytes in [full,appended] {
        let saved=Document::load_mem(&bytes).unwrap();
        let pages=saved.get_pages();
        assert_eq!(pages.len(),3);
        assert_eq!(pages[&3],second);
        for key in ["Contents","MediaBox","CropBox","TrimBox","BleedBox","ArtBox","UserUnit","Rotate","Annots"] {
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
fn ordinary_scan_assembly_kept_pages_match_the_legacy_graph_bytes() {
    let (mut doc, first) = create_test_document();
    let parent=doc.get_dictionary(first).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
    let content=doc.add_object(Stream::new(dictionary! {}, b"0 0 m 50 50 l S".to_vec()));
    doc.get_dictionary_mut(first).unwrap().set("Contents",content);
    doc.get_dictionary_mut(first).unwrap().set("TrimBox",vec![10.into(),10.into(),190.into(),90.into()]);
    let second=doc.add_object(dictionary! {"Type"=>"Page","Parent"=>parent,"Contents"=>content});
    doc.get_dictionary_mut(parent).unwrap().set("Kids",vec![Object::Reference(first),Object::Reference(second)]);
    doc.get_dictionary_mut(parent).unwrap().set("Count",2);
    let input=save_document_to_bytes(&mut doc).unwrap();
    let json=br#"{"catalog":"assembly","pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"wholePage":true,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":100}}]},{"sourcePageIndex":1,"rotationQuarterTurns":0,"wholePage":true,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":100}}]}]}"#;
    let mut plan=parse_split_pages(json).unwrap();
    plan.from_scan_inspection=true;
    let pdf=SourcePdf::open_plaintext(input.as_slice(),input.len() as u64).unwrap();
    let (_,_,actual)=crate::split_output::write_split_pages_full(pdf,&plan,Vec::new()).unwrap();

    // Independent snapshot of the previous assembly graph for this ordinary
    // two-page, annotation-free book. No new planner or split graph invoked.
    let mut pdf=SourcePdf::open_plaintext(input.as_slice(),input.len() as u64).unwrap();
    let mut old=std::mem::take(&mut pdf.document);
    let mut expected=Document::with_version(old.version.clone());
    expected.max_id=old.max_id;
    let old_root=old.root_id().unwrap();
    let new_parent=expected.new_object_id();
    let mut kids=Vec::new();
    let crop=PdfRect{x1:0.0,y1:0.0,x2:200.0,y2:100.0};
    for id in old.get_pages().into_values() {
        let mut page=materialized_page_dictionary(&old,id).unwrap();
        let out=expected.new_object_id();
        page.set("MediaBox",exact_box_object_and_spellings(b"MediaBox",crop).unwrap().0);
        page.set("CropBox",exact_box_object_and_spellings(b"CropBox",crop).unwrap().0);
        for key in [b"BleedBox".as_slice(),b"TrimBox",b"ArtBox"] {page.remove(key);}
        page.set("Rotate",0);
        page.set("Parent",new_parent);
        expected.set_object(out,page);
        kids.push(Object::Reference(out));
    }
    expected.set_object(new_parent,dictionary! {"Type"=>"Pages","Kids"=>kids,"Count"=>2});
    expected.set_object(old_root,dictionary! {"Type"=>"Catalog","Pages"=>new_parent});
    expected.trailer=dictionary! {"Root"=>old_root};
    let packed=crate::page_structure_edit::packs_objects([&old]);
    for id in pdf.stream_ids() {
        if let Some(Object::Stream(stream))=old.objects.get_mut(&id) {
            if stream.content.is_empty() {stream.start_position=Some(0);}
        }
    }
    for (id,object) in old.objects {
        if !matches!(object,Object::Null) {expected.objects.entry(id).or_insert(object);}
    }
    expected.prune_objects();
    let expected=crate::page_structure_edit::write_like_sources(&expected,packed,|id|pdf.stream_range(id),|_,_,_|None,Vec::new()).unwrap();
    assert_eq!(actual,expected);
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
        br#"{"pages":[0,1],"direction":"topBottom","cutPercent":50}"#,&mut sink,
        |done,total| { calls.push((done,total)); if done==1 {Err("cancelled".into())}else{Ok(())} },
        |_| panic!("small split must not append"));
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    assert!(sink.is_empty());
    assert_eq!(calls,vec![(0,2),(1,2)]);
}
