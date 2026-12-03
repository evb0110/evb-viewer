use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use std::fs::{remove_file, write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_TEMP_ID: AtomicUsize = AtomicUsize::new(1);

fn temp_path(prefix: &str, extension: &str) -> PathBuf {
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "evb-ws06-{prefix}-{}-{id}.{extension}",
        std::process::id()
    ))
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"))
        .args(args)
        .output()
        .unwrap()
}

fn run_extract(input: &Path, pages: &str, output: &Path) -> Output {
    let pages_file = temp_path("pages", "txt");
    write(&pages_file, pages).unwrap();
    let result = run_cli(&[
        "extract-pages",
        "--input",
        input.to_str().unwrap(),
        "--pages-file",
        pages_file.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
    ]);
    let _ = remove_file(pages_file);
    result
}

fn run_merge(inputs: &[&Path], output: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_evb-pdf-page-ops"));
    cmd.arg("merge-pages");
    for (idx, path) in inputs.iter().enumerate() {
        if idx == 0 {
            cmd.arg("--input").arg(path);
        } else {
            cmd.arg("--source").arg(path);
        }
    }
    cmd.arg("--output").arg(output);
    cmd.output().unwrap()
}

fn run_insert(input: &Path, insertion: &Path, after_page: u32, output: &Path) -> Output {
    let after = after_page.to_string();
    run_cli(&[
        "insert-pages",
        "--input",
        input.to_str().unwrap(),
        "--source",
        insertion.to_str().unwrap(),
        "--after-page",
        &after,
        "--output",
        output.to_str().unwrap(),
    ])
}

fn run_split(input: &Path, output: &Path, instructions_json: &str) -> Output {
    let instructions = temp_path("split-inst", "json");
    write(&instructions, instructions_json).unwrap();
    let result = run_cli(&[
        "split-pages",
        "--input",
        input.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--instructions-file",
        instructions.to_str().unwrap(),
    ]);
    let _ = remove_file(instructions);
    result
}

fn add_helvetica_font(doc: &mut Document) -> ObjectId {
    doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    })
}

fn build_single_page_tagged_pdf(elem_has_pg: bool, kid_kind: &str) -> Document {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = add_helvetica_font(&mut doc);
    let content = doc.add_object(Stream::new(
        dictionary! {},
        b"/P << /MCID 0 >> BDC BT /F1 11 Tf 10 20 Td (TAGGED) Tj ET EMC\n".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => content,
        "StructParents" => 0,
    });
    doc.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }
        .into(),
    );
    let root_id = doc.new_object_id();
    let kid = match kid_kind {
        "int" => Object::Integer(0),
        "mcr-pg" => Object::Dictionary(dictionary! {
            "Type" => "MCR",
            "Pg" => page_id,
            "MCID" => 0,
        }),
        "mcr-nopg" => Object::Dictionary(dictionary! {
            "Type" => "MCR",
            "MCID" => 0,
        }),
        "mc-dict" => Object::Dictionary(dictionary! {
            "MCID" => 0,
        }),
        "mc-dict-pg" => Object::Dictionary(dictionary! {
            "MCID" => 0,
            "Pg" => page_id,
        }),
        other => panic!("unknown kid_kind {other}"),
    };
    let mut elem = dictionary! {
        "Type" => "StructElem",
        "S" => "P",
        "P" => root_id,
        "K" => kid,
    };
    if elem_has_pg {
        elem.set("Pg", page_id);
    }
    let elem_id = doc.add_object(elem);
    let parent_tree_id = doc.add_object(dictionary! {
        "Nums" => vec![0.into(), Object::Array(vec![Object::Reference(elem_id)])],
    });
    doc.objects.insert(
        root_id,
        dictionary! {
            "Type" => "StructTreeRoot",
            "K" => elem_id,
            "ParentTree" => parent_tree_id,
            "ParentTreeNextKey" => 1,
        }
        .into(),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "StructTreeRoot" => root_id,
        "MarkInfo" => dictionary! { "Marked" => true },
    });
    doc.trailer.set("Root", catalog_id);
    doc
}

#[test]
fn l18_l19_extract_preserves_full_pg_by_kid_kind_matrix() {
    for elem_has_pg in [true, false] {
        for kid_kind in ["int", "mcr-pg", "mcr-nopg", "mc-dict", "mc-dict-pg"] {
            let mut source = build_single_page_tagged_pdf(elem_has_pg, kid_kind);
            let input = temp_path(&format!("matrix-{elem_has_pg}-{kid_kind}-in"), "pdf");
            let output = temp_path(&format!("matrix-{elem_has_pg}-{kid_kind}-out"), "pdf");
            source.save(&input).unwrap();

            let res = run_extract(&input, "1", &output);
            assert!(
                res.status.success(),
                "extract failed for ({elem_has_pg}, {kid_kind}): {}",
                String::from_utf8_lossy(&res.stderr)
            );

            let out = Document::load(&output).unwrap();
            let catalog = out.catalog().unwrap();
            assert!(
                catalog.has(b"StructTreeRoot"),
                "StructTreeRoot dropped for ({elem_has_pg}, {kid_kind})"
            );
            assert!(
                catalog.has(b"MarkInfo"),
                "MarkInfo dropped for ({elem_has_pg}, {kid_kind})"
            );

            let out_page_id = out.get_pages()[&1];
            let out_page = out.get_dictionary(out_page_id).unwrap();
            let sp = out_page
                .get(b"StructParents")
                .unwrap_or_else(|_| {
                    panic!("Page /StructParents dropped for ({elem_has_pg}, {kid_kind})")
                })
                .as_i64()
                .unwrap();
            assert_eq!(
                sp, 0,
                "expected /StructParents 0 for ({elem_has_pg}, {kid_kind})"
            );

            let root = out
                .dereference(catalog.get(b"StructTreeRoot").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            let (elem_id, elem_obj) = out.dereference(root.get(b"K").unwrap()).unwrap();
            let elem_id = elem_id.unwrap();
            let elem_dict = elem_obj.as_dict().unwrap();
            assert_eq!(elem_dict.get(b"S").unwrap().as_name().unwrap(), b"P");

            // ParentTree[0] must be [elem_id].
            let pt = out
                .dereference(root.get(b"ParentTree").unwrap())
                .unwrap()
                .1
                .as_dict()
                .unwrap();
            let nums = pt.get(b"Nums").unwrap().as_array().unwrap();
            assert_eq!(nums.len(), 2);
            assert_eq!(nums[0].as_i64().unwrap(), 0);
            let slots = nums[1].as_array().unwrap();
            assert_eq!(slots, &vec![Object::Reference(elem_id)]);

            // Page link must exist either on element /Pg or on MCR /Pg.
            let k = elem_dict.get(b"K").unwrap();
            match k {
                Object::Integer(0) => {
                    assert_eq!(
                        elem_dict.get(b"Pg").unwrap().as_reference().unwrap(),
                        out_page_id
                    );
                }
                Object::Dictionary(mcr) => {
                    assert_eq!(mcr.get(b"MCID").unwrap().as_i64().unwrap(), 0);
                    assert_eq!(mcr.get(b"Pg").unwrap().as_reference().unwrap(), out_page_id);
                }
                other => panic!("unexpected /K {other:?} for ({elem_has_pg}, {kid_kind})"),
            }

            let _ = remove_file(input);
            let _ = remove_file(output);
        }
    }
}

#[test]
fn l18_l19_multi_page_struct_elem_and_sparse_parent_tree_slots() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = add_helvetica_font(&mut doc);
    let c1 = doc.add_object(Stream::new(
        dictionary! {},
        b"/P << /MCID 0 >> BDC BT /F1 11 Tf 10 20 Td (P1-A) Tj ET EMC /P << /MCID 5 >> BDC BT /F1 11 Tf 10 40 Td (P1-B) Tj ET EMC\n".to_vec(),
    ));
    let c2 = doc.add_object(Stream::new(
        dictionary! {},
        b"/P << /MCID 2 >> BDC BT /F1 11 Tf 10 20 Td (P2-C) Tj ET EMC\n".to_vec(),
    ));
    let p1 = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => c1, "StructParents" => 0,
    });
    let p2 = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => c2, "StructParents" => 1,
    });
    doc.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(p1), Object::Reference(p2)],
            "Count" => 2,
        }
        .into(),
    );
    let root_id = doc.new_object_id();
    // Multi-page element without /Pg spanning page 1 (MCID 0) and page 2 (MCID 2).
    let span_elem = doc.add_object(dictionary! {
        "Type" => "StructElem", "S" => "P", "P" => root_id,
        "K" => vec![Object::Integer(0), Object::Integer(2)],
    });
    // Sparse slot 5 on page 1 only (no /Pg).
    let sparse_elem = doc.add_object(dictionary! {
        "Type" => "StructElem", "S" => "Span", "P" => root_id,
        "K" => Object::Integer(5),
    });
    // Indirect /Nums array on ParentTree with sparse nulls between 0 and 5.
    let nums_id = doc.add_object(Object::Array(vec![
        0.into(),
        Object::Array(vec![
            Object::Reference(span_elem),
            Object::Null,
            Object::Null,
            Object::Null,
            Object::Null,
            Object::Reference(sparse_elem),
        ]),
        1.into(),
        Object::Array(vec![
            Object::Null,
            Object::Null,
            Object::Reference(span_elem),
        ]),
    ]));
    let pt_id = doc.add_object(dictionary! { "Nums" => nums_id });
    doc.objects.insert(
        root_id,
        dictionary! {
            "Type" => "StructTreeRoot",
            "K" => vec![Object::Reference(span_elem), Object::Reference(sparse_elem)],
            "ParentTree" => pt_id,
            "ParentTreeNextKey" => 2,
        }
        .into(),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages_id,
        "StructTreeRoot" => root_id, "MarkInfo" => dictionary! { "Marked" => true },
    });
    doc.trailer.set("Root", catalog_id);

    let input = temp_path("multipage-sparse-in", "pdf");
    let out_both = temp_path("multipage-sparse-both", "pdf");
    let out_p1 = temp_path("multipage-sparse-p1", "pdf");
    let out_p2 = temp_path("multipage-sparse-p2", "pdf");
    doc.save(&input).unwrap();

    // 1. Both pages kept: span_elem keeps ONE ID with promoted cross-page MCRs; sparse length 6 preserved.
    let res_both = run_extract(&input, "1-2", &out_both);
    assert!(
        res_both.status.success(),
        "{}",
        String::from_utf8_lossy(&res_both.stderr)
    );
    let both = Document::load(&out_both).unwrap();
    let both_pages = both.get_pages();
    let both_root = both
        .dereference(both.catalog().unwrap().get(b"StructTreeRoot").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let top_kids = both_root.get(b"K").unwrap().as_array().unwrap();
    assert_eq!(top_kids.len(), 2);
    let span_out_id = top_kids[0].as_reference().unwrap();
    let sparse_out_id = top_kids[1].as_reference().unwrap();
    let span_out = both.get_dictionary(span_out_id).unwrap();
    assert!(
        span_out.get(b"Pg").is_err(),
        "multi-page element must not force single /Pg"
    );
    let span_kids = span_out.get(b"K").unwrap().as_array().unwrap();
    assert_eq!(span_kids.len(), 2);
    assert_eq!(
        span_kids[0]
            .as_dict()
            .unwrap()
            .get(b"Pg")
            .unwrap()
            .as_reference()
            .unwrap(),
        both_pages[&1]
    );
    assert_eq!(
        span_kids[1]
            .as_dict()
            .unwrap()
            .get(b"Pg")
            .unwrap()
            .as_reference()
            .unwrap(),
        both_pages[&2]
    );
    let pt_both = both
        .dereference(both_root.get(b"ParentTree").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let nums_both = pt_both.get(b"Nums").unwrap().as_array().unwrap();
    let p1_slots = nums_both[1].as_array().unwrap();
    assert_eq!(p1_slots.len(), 6);
    assert_eq!(p1_slots[0], Object::Reference(span_out_id));
    assert_eq!(p1_slots[1], Object::Null);
    assert_eq!(p1_slots[4], Object::Null);
    assert_eq!(p1_slots[5], Object::Reference(sparse_out_id));
    let p2_slots = nums_both[3].as_array().unwrap();
    assert_eq!(p2_slots.len(), 3);
    assert_eq!(p2_slots[2], Object::Reference(span_out_id));

    // 2. Only page 1 extracted: span_elem drops page 2 kid; sparse slot 5 keeps exact index 5.
    assert!(run_extract(&input, "1", &out_p1).status.success());
    let p1_doc = Document::load(&out_p1).unwrap();
    let p1_root = p1_doc
        .dereference(p1_doc.catalog().unwrap().get(b"StructTreeRoot").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let p1_pt = p1_doc
        .dereference(p1_root.get(b"ParentTree").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let p1_nums = p1_pt.get(b"Nums").unwrap().as_array().unwrap();
    assert_eq!(p1_nums.len(), 2);
    assert_eq!(p1_nums[1].as_array().unwrap().len(), 6);

    // 3. Only page 2 extracted: sparse_elem dropped, span_elem survives with only MCID 2 on page 2.
    assert!(run_extract(&input, "2", &out_p2).status.success());
    let p2_doc = Document::load(&out_p2).unwrap();
    let p2_root = p2_doc
        .dereference(p2_doc.catalog().unwrap().get(b"StructTreeRoot").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let p2_top = p2_root.get(b"K").unwrap().as_array().unwrap();
    assert_eq!(p2_top.len(), 1);
    let p2_span_id = p2_top[0].as_reference().unwrap();
    let p2_pt = p2_doc
        .dereference(p2_root.get(b"ParentTree").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let p2_nums = p2_pt.get(b"Nums").unwrap().as_array().unwrap();
    assert_eq!(p2_nums.len(), 2);
    assert_eq!(p2_nums[1].as_array().unwrap().len(), 3);
    assert_eq!(
        p2_nums[1].as_array().unwrap()[2],
        Object::Reference(p2_span_id)
    );

    for f in [input, out_both, out_p1, out_p2] {
        let _ = remove_file(f);
    }
}

#[test]
fn l18_l19_merge_remaps_colliding_struct_parents_rolemap_classmap_and_idtree() {
    let make_tagged = |role_target: &str, class_color: i64, text: &str| -> Document {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let font_id = add_helvetica_font(&mut doc);
        let content = doc.add_object(Stream::new(
            dictionary! {},
            format!("/Custom << /MCID 0 >> BDC BT /F1 11 Tf 10 20 Td ({text}) Tj ET EMC\n")
                .into_bytes(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content, "StructParents" => 0,
        });
        doc.objects.insert(
            pages_id,
            dictionary! {
                "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1,
            }
            .into(),
        );
        let root_id = doc.new_object_id();
        let elem_id = doc.add_object(dictionary! {
            "Type" => "StructElem",
            "S" => "Custom",
            "C" => "StyleA",
            "ID" => Object::string_literal("node-1"),
            "P" => root_id,
            "K" => 0,
        });
        let pt_id = doc.add_object(dictionary! {
            "Nums" => vec![0.into(), Object::Array(vec![Object::Reference(elem_id)])],
        });
        let id_tree = doc.add_object(dictionary! {
            "Names" => vec![Object::string_literal("node-1"), Object::Reference(elem_id)],
        });
        doc.objects.insert(
            root_id,
            dictionary! {
                "Type" => "StructTreeRoot",
                "K" => vec![Object::Reference(elem_id)],
                "ParentTree" => pt_id,
                "ParentTreeNextKey" => 1,
                "RoleMap" => dictionary! { "Custom" => role_target },
                "ClassMap" => dictionary! { "StyleA" => dictionary! { "O" => "Layout", "Val" => class_color } },
                "IDTree" => id_tree,
            }
            .into(),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages_id,
            "StructTreeRoot" => root_id, "MarkInfo" => dictionary! { "Marked" => true },
        });
        doc.trailer.set("Root", catalog_id);
        doc
    };

    let mut d1 = make_tagged("P", 1, "DOC1");
    let mut d2 = make_tagged("H1", 2, "DOC2");
    let p1 = temp_path("merge-tags-1", "pdf");
    let p2 = temp_path("merge-tags-2", "pdf");
    let merged_path = temp_path("merge-tags-out", "pdf");
    d1.save(&p1).unwrap();
    d2.save(&p2).unwrap();

    let res = run_merge(&[&p1, &p2], &merged_path);
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    let merged = Document::load(&merged_path).unwrap();
    let pages = merged.get_pages();
    assert_eq!(pages.len(), 2);
    let sp1 = merged
        .get_dictionary(pages[&1])
        .unwrap()
        .get(b"StructParents")
        .unwrap()
        .as_i64()
        .unwrap();
    let sp2 = merged
        .get_dictionary(pages[&2])
        .unwrap()
        .get(b"StructParents")
        .unwrap()
        .as_i64()
        .unwrap();
    assert_eq!(sp1, 0);
    assert_eq!(
        sp2, 1,
        "colliding secondary /StructParents 0 must be remapped to 1"
    );

    let root = merged
        .dereference(merged.catalog().unwrap().get(b"StructTreeRoot").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert_eq!(root.get(b"ParentTreeNextKey").unwrap().as_i64().unwrap(), 2);
    let kids = root.get(b"K").unwrap().as_array().unwrap();
    assert_eq!(kids.len(), 2);
    let e1 = merged
        .get_dictionary(kids[0].as_reference().unwrap())
        .unwrap();
    let e2 = merged
        .get_dictionary(kids[1].as_reference().unwrap())
        .unwrap();
    assert_eq!(e1.get(b"S").unwrap().as_name().unwrap(), b"Custom");
    assert_ne!(e2.get(b"S").unwrap().as_name().unwrap(), b"Custom");
    let role_map = root.get(b"RoleMap").unwrap().as_dict().unwrap();
    assert_eq!(role_map.get(b"Custom").unwrap().as_name().unwrap(), b"P");
    assert_eq!(
        role_map
            .get(e2.get(b"S").unwrap().as_name().unwrap())
            .unwrap()
            .as_name()
            .unwrap(),
        b"H1"
    );
    assert_eq!(e1.get(b"C").unwrap().as_name().unwrap(), b"StyleA");
    assert_ne!(e2.get(b"C").unwrap().as_name().unwrap(), b"StyleA");
    assert_eq!(e1.get(b"ID").unwrap().as_str().unwrap(), b"node-1");
    assert_ne!(e2.get(b"ID").unwrap().as_str().unwrap(), b"node-1");

    for f in [p1, p2, merged_path] {
        let _ = remove_file(f);
    }
}

#[test]
fn l18_l19_form_xobject_and_shared_form_do_disambiguation() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = add_helvetica_font(&mut doc);
    let form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "StructParents" => 0,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        },
        b"/P << /MCID 0 >> BDC BT /F1 11 Tf 10 20 Td (FORM-TAG) Tj ET EMC\n".to_vec(),
    ));
    let shared_res = dictionary! { "XObject" => dictionary! { "Fm" => form_id } };
    // Page 1 invokes /Fm Do; Page 2 lists /Fm in Resources but does NOT invoke it.
    let c1 = doc.add_object(Stream::new(dictionary! {}, b"/Fm Do\n".to_vec()));
    let c2 = doc.add_object(Stream::new(dictionary! {}, b"q Q\n".to_vec()));
    let p1 = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => shared_res.clone(),
        "Contents" => c1,
    });
    let p2 = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => shared_res,
        "Contents" => c2,
    });
    doc.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(p1), Object::Reference(p2)],
            "Count" => 2,
        }
        .into(),
    );
    let root_id = doc.new_object_id();
    // MCR omits /Pg on purpose; /Do invocation must identify Page 1.
    let elem_id = doc.add_object(dictionary! {
        "Type" => "StructElem", "S" => "P", "P" => root_id,
        "K" => dictionary! { "Type" => "MCR", "Stm" => form_id, "MCID" => 0 },
    });
    let pt_id = doc.add_object(dictionary! {
        "Nums" => vec![0.into(), Object::Array(vec![Object::Reference(elem_id)])],
    });
    doc.objects.insert(
        root_id,
        dictionary! {
            "Type" => "StructTreeRoot", "K" => elem_id,
            "ParentTree" => pt_id, "ParentTreeNextKey" => 1,
        }
        .into(),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages_id,
        "StructTreeRoot" => root_id, "MarkInfo" => dictionary! { "Marked" => true },
    });
    doc.trailer.set("Root", catalog_id);

    let input = temp_path("form-do-in", "pdf");
    let output = temp_path("form-do-out", "pdf");
    doc.save(&input).unwrap();

    let res = run_extract(&input, "1-2", &output);
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    let out = Document::load(&output).unwrap();
    let out_pages = out.get_pages();
    let root = out
        .dereference(out.catalog().unwrap().get(b"StructTreeRoot").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let elem = out
        .dereference(root.get(b"K").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let mcr = elem.get(b"K").unwrap().as_dict().unwrap();
    assert_eq!(
        mcr.get(b"Pg").unwrap().as_reference().unwrap(),
        out_pages[&1],
        "Do invocation must disambiguate shared Form MCR to Page 1"
    );
    let out_stm_id = mcr.get(b"Stm").unwrap().as_reference().unwrap();
    let out_stm = out.get_object(out_stm_id).unwrap().as_stream().unwrap();
    assert_eq!(
        out_stm
            .dict
            .get(b"StructParents")
            .unwrap()
            .as_i64()
            .unwrap(),
        0
    );

    for f in [input, output] {
        let _ = remove_file(f);
    }
}

fn build_hidden_layer_pdf(layer_name: &str, text: &str, dangling_config: bool) -> Document {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = add_helvetica_font(&mut doc);
    let ocg_id = doc.add_object(dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal(layer_name),
    });
    let content = doc.add_object(Stream::new(
        dictionary! {},
        format!(
            "/OC /L BDC\n1 0 0 rg 0 0 200 100 re f\nBT /F1 11 Tf 10 20 Td ({text}) Tj ET\nEMC\n"
        )
        .into_bytes(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => dictionary! {
            "Font" => dictionary! { "F1" => font_id },
            "Properties" => dictionary! { "L" => ocg_id },
        },
        "Contents" => content,
    });
    doc.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1,
        }
        .into(),
    );
    let configs = if dangling_config {
        vec![Object::Reference((999, 0))]
    } else {
        vec![Object::Dictionary(dictionary! {
            "Name" => Object::string_literal("Show"),
            "BaseState" => "ON",
            "Order" => vec![Object::Reference(ocg_id)],
        })]
    };
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "OCProperties" => dictionary! {
            "OCGs" => vec![Object::Reference(ocg_id)],
            "D" => dictionary! {
                "Name" => Object::string_literal("Default"),
                "BaseState" => "ON",
                "OFF" => vec![Object::Reference(ocg_id)],
                "Order" => vec![Object::Reference(ocg_id)],
            },
            "Configs" => configs,
        },
    });
    doc.trailer.set("Root", catalog_id);
    doc
}

fn build_plain_pdf(text: &str) -> Document {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = add_helvetica_font(&mut doc);
    let content = doc.add_object(Stream::new(
        dictionary! {},
        format!("BT /F1 11 Tf 10 20 Td ({text}) Tj ET\n").into_bytes(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => content,
    });
    doc.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1,
        }
        .into(),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    doc
}

#[test]
fn l09_split_prunes_dangling_configs_and_refuses_unreadable_d() {
    let mut damaged = build_hidden_layer_pdf("Optional hidden", "HIDDEN LAYER", true);
    let input = temp_path("l09-damaged-in", "pdf");
    let output = temp_path("l09-damaged-out", "pdf");
    damaged.save(&input).unwrap();

    let instructions = r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":100}}]}]}"#;
    let res = run_split(&input, &output, instructions);
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );

    let split = Document::load(&output).unwrap();
    let props = split
        .dereference(split.catalog().unwrap().get(b"OCProperties").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let ocgs = props.get(b"OCGs").unwrap().as_array().unwrap();
    assert_eq!(ocgs.len(), 1);
    assert!(
        props.get(b"Configs").is_err(),
        "dangling config entry must be pruned"
    );
    let d = props.get(b"D").unwrap().as_dict().unwrap();
    assert_eq!(d.get(b"OFF").unwrap().as_array().unwrap(), ocgs);

    // Now test unreadable /D refusal (dangling /D reference).
    let bad_d_in = temp_path("l09-bad-d-in", "pdf");
    let bad_d_out = temp_path("l09-bad-d-out", "pdf");
    damaged
        .catalog_mut()
        .unwrap()
        .get_mut(b"OCProperties")
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("D", Object::Reference((888, 0)));
    damaged.save(&bad_d_in).unwrap();

    let refused = run_split(&bad_d_in, &bad_d_out, instructions);
    assert!(!refused.status.success(), "unreadable /D must be refused");
    assert!(!bad_d_out.exists(), "refused split must not publish output");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("invalid-request"), "stderr: {stderr}");

    for f in [input, output, bad_d_in, bad_d_out] {
        let _ = remove_file(f);
    }
}

#[test]
fn l10_merge_and_insert_preserve_hidden_layers_for_plain_and_layered_primaries() {
    let mut plain = build_plain_pdf("VISIBLE PRIMARY");
    let mut primary_layered = build_hidden_layer_pdf("Primary Hidden", "PRIMARY HIDDEN", false);
    let mut secondary_layered = build_hidden_layer_pdf("Secondary Hidden", "HIDDEN LAYER", false);

    let plain_path = temp_path("l10-plain", "pdf");
    let primary_path = temp_path("l10-primary-layered", "pdf");
    let secondary_path = temp_path("l10-secondary-layered", "pdf");
    plain.save(&plain_path).unwrap();
    primary_layered.save(&primary_path).unwrap();
    secondary_layered.save(&secondary_path).unwrap();

    let merge_plain = temp_path("l10-merge-plain", "pdf");
    let insert_plain = temp_path("l10-insert-plain", "pdf");
    let merge_layered = temp_path("l10-merge-layered", "pdf");
    let insert_layered = temp_path("l10-insert-layered", "pdf");

    assert!(run_merge(&[&plain_path, &secondary_path], &merge_plain)
        .status
        .success());
    assert!(run_insert(&plain_path, &secondary_path, 1, &insert_plain)
        .status
        .success());
    assert!(run_merge(&[&primary_path, &secondary_path], &merge_layered)
        .status
        .success());
    assert!(
        run_insert(&primary_path, &secondary_path, 1, &insert_layered)
            .status
            .success()
    );

    // Plain primary + layered secondary: 1 OCG, OFF in /D, Order preserved.
    for path in [&merge_plain, &insert_plain] {
        let out = Document::load(path).unwrap();
        let props = out
            .dereference(out.catalog().unwrap().get(b"OCProperties").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let ocgs = props.get(b"OCGs").unwrap().as_array().unwrap();
        assert_eq!(ocgs.len(), 1);
        let d = props.get(b"D").unwrap().as_dict().unwrap();
        assert_eq!(d.get(b"BaseState").unwrap().as_name().unwrap(), b"ON");
        assert_eq!(d.get(b"OFF").unwrap().as_array().unwrap(), ocgs);
        assert_eq!(d.get(b"Order").unwrap().as_array().unwrap(), ocgs);
        // Verify page 2's resource /L matches the mapped OCG in /OFF.
        let p2 = out.get_dictionary(out.get_pages()[&2]).unwrap();
        let res = out
            .dereference(p2.get(b"Resources").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let props_res = out
            .dereference(res.get(b"Properties").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        assert_eq!(props_res.get(b"L").unwrap(), &ocgs[0]);
    }

    // Layered primary + layered secondary: 2 distinct OCGs, BOTH OFF in /D, and
    // multi-source alternate configs use /BaseState /Unchanged confined to their own source.
    for path in [&merge_layered, &insert_layered] {
        let out = Document::load(path).unwrap();
        let props = out
            .dereference(out.catalog().unwrap().get(b"OCProperties").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let ocgs = props.get(b"OCGs").unwrap().as_array().unwrap();
        assert_eq!(ocgs.len(), 2);
        assert_ne!(ocgs[0], ocgs[1]);
        let d = props.get(b"D").unwrap().as_dict().unwrap();
        assert_eq!(d.get(b"BaseState").unwrap().as_name().unwrap(), b"ON");
        assert_eq!(d.get(b"OFF").unwrap().as_array().unwrap(), ocgs);
        assert_eq!(d.get(b"Order").unwrap().as_array().unwrap(), ocgs);
        let configs = props.get(b"Configs").unwrap().as_array().unwrap();
        assert_eq!(configs.len(), 2);
        for (idx, cfg_obj) in configs.iter().enumerate() {
            let cfg = cfg_obj.as_dict().unwrap();
            assert_eq!(
                cfg.get(b"BaseState").unwrap().as_name().unwrap(),
                b"Unchanged"
            );
            assert_eq!(
                cfg.get(b"ON").unwrap().as_array().unwrap(),
                &vec![ocgs[idx].clone()]
            );
            assert!(cfg.get(b"OFF").is_err());
        }
    }

    for f in [
        plain_path,
        primary_path,
        secondary_path,
        merge_plain,
        insert_plain,
        merge_layered,
        insert_layered,
    ] {
        let _ = remove_file(f);
    }
}

#[test]
fn l18_l19_objr_annotation_and_ambiguous_mcid_content_evidence() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = add_helvetica_font(&mut doc);
    // Page 1 has MCID 0; Page 2 has NO MCID 0, only MCID 1, even though both pages share key 0.
    let c1 = doc.add_object(Stream::new(
        dictionary! {},
        b"/P << /MCID 0 >> BDC BT /F1 11 Tf 10 20 Td (ONLY-ON-P1) Tj ET EMC\n".to_vec(),
    ));
    let c2 = doc.add_object(Stream::new(
        dictionary! {},
        b"/P << /MCID 1 >> BDC BT /F1 11 Tf 10 20 Td (ONLY-MCID1-ON-P2) Tj ET EMC\n".to_vec(),
    ));
    let p1 = doc.new_object_id();
    let p2 = doc.new_object_id();
    let annot_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "P" => p1,
        "Rect" => vec![0.into(), 0.into(), 50.into(), 20.into()],
        "StructParent" => 5,
    });
    doc.objects.insert(
        p1,
        dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => c1,
            "Annots" => vec![Object::Reference(annot_id)],
            "StructParents" => 0,
        }
        .into(),
    );
    doc.objects.insert(
        p2,
        dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => c2,
            "StructParents" => 0,
        }
        .into(),
    );
    doc.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(p1), Object::Reference(p2)],
            "Count" => 2,
        }
        .into(),
    );
    let root_id = doc.new_object_id();
    let p_elem = doc.add_object(dictionary! {
        "Type" => "StructElem", "S" => "P", "P" => root_id,
        "K" => 0,
    });
    let link_elem = doc.add_object(dictionary! {
        "Type" => "StructElem", "S" => "Link", "P" => root_id,
        "K" => dictionary! { "Type" => "OBJR", "Obj" => annot_id },
    });
    let pt_id = doc.add_object(dictionary! {
        "Nums" => vec![
            0.into(), Object::Array(vec![Object::Reference(p_elem)]),
            5.into(), Object::Reference(link_elem),
        ],
    });
    doc.objects.insert(
        root_id,
        dictionary! {
            "Type" => "StructTreeRoot",
            "K" => vec![Object::Reference(p_elem), Object::Reference(link_elem)],
            "ParentTree" => pt_id,
            "ParentTreeNextKey" => 6,
        }
        .into(),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages_id,
        "StructTreeRoot" => root_id, "MarkInfo" => dictionary! { "Marked" => true },
    });
    doc.trailer.set("Root", catalog_id);

    let input = temp_path("objr-ambig-in", "pdf");
    let output = temp_path("objr-ambig-out", "pdf");
    doc.save(&input).unwrap();

    let res = run_extract(&input, "1-2", &output);
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    let out = Document::load(&output).unwrap();
    let out_pages = out.get_pages();
    let root = out
        .dereference(out.catalog().unwrap().get(b"StructTreeRoot").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let kids = root.get(b"K").unwrap().as_array().unwrap();
    assert_eq!(kids.len(), 2);
    // Ambiguous same-source key 0 disambiguated to Page 1 only via BDC /MCID 0 evidence.
    let out_p = out.get_dictionary(kids[0].as_reference().unwrap()).unwrap();
    let p_mcr = out_p.get(b"K").unwrap().as_dict().unwrap();
    assert_eq!(
        p_mcr.get(b"Pg").unwrap().as_reference().unwrap(),
        out_pages[&1]
    );
    assert!(out
        .get_dictionary(out_pages[&1])
        .unwrap()
        .has(b"StructParents"));
    assert!(!out
        .get_dictionary(out_pages[&2])
        .unwrap()
        .has(b"StructParents"));

    // OBJR annotation keeps StructParent and remapped /Obj and /Pg.
    let out_link_id = kids[1].as_reference().unwrap();
    let out_link = out.get_dictionary(out_link_id).unwrap();
    let objr = out_link.get(b"K").unwrap().as_dict().unwrap();
    let out_annot_id = objr.get(b"Obj").unwrap().as_reference().unwrap();
    assert_eq!(
        objr.get(b"Pg").unwrap().as_reference().unwrap(),
        out_pages[&1]
    );
    assert_eq!(
        out.get_dictionary(out_annot_id)
            .unwrap()
            .get(b"StructParent")
            .unwrap()
            .as_i64()
            .unwrap(),
        5
    );

    for f in [input, output] {
        let _ = remove_file(f);
    }
}

#[test]
fn l10_oc_hierarchy_basestate_off_rbgroups_locked_and_as_merge_cleanly() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let g_on =
        doc.add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal("On") });
    let g_conflict = doc
        .add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal("Conflict") });
    let g_off =
        doc.add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal("Off") });
    let contents_id = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => dictionary! {
            "Properties" => dictionary! { "A" => g_on, "B" => g_conflict, "C" => g_off },
        },
        "Contents" => contents_id,
    });
    doc.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(page_id)], "Count" => 1,
        }
        .into(),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "OCProperties" => dictionary! {
            "OCGs" => vec![Object::Reference(g_on), Object::Reference(g_conflict), Object::Reference(g_off)],
            "D" => dictionary! {
                "BaseState" => "OFF",
                "ON" => vec![Object::Reference(g_on), Object::Reference(g_conflict)],
                "OFF" => vec![Object::Reference(g_conflict)],
                "Order" => vec![
                    Object::Array(vec![
                        Object::string_literal("Group"),
                        Object::Reference(g_on),
                        Object::Reference((999, 0)),
                    ]),
                    Object::Array(vec![
                        Object::string_literal("EmptyAfterPrune"),
                        Object::Reference((998, 0)),
                    ]),
                ],
                "Locked" => vec![Object::Reference(g_off), Object::Reference(g_off), Object::Reference((997, 0))],
                "RBGroups" => vec![
                    Object::Array(vec![Object::Reference(g_on), Object::Reference(g_off)]),
                    Object::Array(vec![Object::Reference(g_on), Object::Reference((996, 0))]),
                ],
                "AS" => vec![
                    Object::Dictionary(dictionary! {
                        "Event" => "View",
                        "Category" => vec![Object::Name(b"Zoom".to_vec())],
                        "OCGs" => vec![Object::Reference(g_on), Object::Reference((995, 0))],
                    }),
                    Object::Dictionary(dictionary! {
                        "Event" => "View",
                        "Category" => vec![Object::Name(b"Zoom".to_vec())],
                        "OCGs" => vec![Object::Reference((994, 0))],
                    }),
                ],
            },
        },
    });
    doc.trailer.set("Root", catalog_id);

    let input = temp_path("l10-rich-in", "pdf");
    let output = temp_path("l10-rich-out", "pdf");
    doc.save(&input).unwrap();

    assert!(run_extract(&input, "1", &output).status.success());
    let out = Document::load(&output).unwrap();
    let props = out
        .dereference(out.catalog().unwrap().get(b"OCProperties").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    let ocgs = props.get(b"OCGs").unwrap().as_array().unwrap();
    assert_eq!(ocgs.len(), 3);
    let (m_on, m_conflict, m_off) = (&ocgs[0], &ocgs[1], &ocgs[2]);
    let d = props.get(b"D").unwrap().as_dict().unwrap();
    assert_eq!(d.get(b"BaseState").unwrap().as_name().unwrap(), b"ON");
    // OFF wins conflict over ON, and g_off stayed off from BaseState /OFF.
    assert_eq!(
        d.get(b"OFF").unwrap().as_array().unwrap(),
        &vec![m_conflict.clone(), m_off.clone()]
    );
    // Nested labeled order kept for Group, dropped for EmptyAfterPrune.
    assert_eq!(
        d.get(b"Order").unwrap().as_array().unwrap(),
        &vec![Object::Array(vec![
            Object::string_literal("Group"),
            m_on.clone(),
        ])]
    );
    // Locked deduplicated and dangling pruned.
    assert_eq!(
        d.get(b"Locked").unwrap().as_array().unwrap(),
        &vec![m_off.clone()]
    );
    // RBGroups kept 2-group row, dropped 1-group row.
    assert_eq!(
        d.get(b"RBGroups").unwrap().as_array().unwrap(),
        &vec![Object::Array(vec![m_on.clone(), m_off.clone()])]
    );
    // AS kept first rule with valid OCG, dropped second rule with 0 valid OCGs.
    let as_arr = d.get(b"AS").unwrap().as_array().unwrap();
    assert_eq!(as_arr.len(), 1);
    assert_eq!(
        as_arr[0]
            .as_dict()
            .unwrap()
            .get(b"OCGs")
            .unwrap()
            .as_array()
            .unwrap(),
        &vec![m_on.clone()]
    );

    for f in [input, output] {
        let _ = remove_file(f);
    }
}
