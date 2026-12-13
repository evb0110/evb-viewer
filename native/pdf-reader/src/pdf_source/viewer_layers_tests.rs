use super::{apply_slice_layers, LayerConfig, LayerIntent, LayerPolicy, ResolvedLayers};
use evb_pdf_wasm_support::{NativeError, NativeErrorCode};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use std::collections::HashSet;
use std::error::Error;

fn make_base_doc() -> (Document, ObjectId, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let catalog_id = (1, 0);
    let pages_id = (2, 0);
    let page_id = (3, 0);
    doc.max_id = 3;
    doc.objects.insert(
        catalog_id,
        Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1_i64,
        }),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => dictionary! {},
        }),
    );
    doc.trailer.set("Root", catalog_id);
    (doc, catalog_id, page_id)
}

fn add_ocg(
    doc: &mut Document,
    name: &str,
    view_state: Option<&str>,
    print_state: Option<&str>,
) -> ObjectId {
    let mut dict = dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal(name),
    };
    if view_state.is_some() || print_state.is_some() {
        let mut usage = Dictionary::new();
        if let Some(vs) = view_state {
            usage.set("View", dictionary! { "ViewState" => vs });
        }
        if let Some(ps) = print_state {
            usage.set("Print", dictionary! { "PrintState" => ps });
        }
        dict.set("Usage", usage);
    }
    doc.add_object(dict)
}

fn assert_error_code(err: Box<dyn Error>, expected: NativeErrorCode) {
    let native = err
        .downcast_ref::<NativeError>()
        .unwrap_or_else(|| panic!("expected NativeError({expected:?}), got: {err}"));
    assert_eq!(native.code, expected, "error message: {}", native.message);
}

#[test]
fn defaults_and_serde_contracts_match_evb_layer_policy() {
    assert_eq!(
        LayerConfig::default(),
        LayerConfig::new(LayerPolicy::IntentUsage, LayerIntent::Display)
    );
    assert_eq!(
        serde_json::from_str::<LayerPolicy>("\"intent-usage\"").unwrap(),
        LayerPolicy::IntentUsage
    );
    assert_eq!(
        serde_json::from_str::<LayerPolicy>("\"pdf-default\"").unwrap(),
        LayerPolicy::PdfDefault
    );
    assert!(serde_json::from_str::<LayerPolicy>("\"unknown\"").is_err());

    assert_eq!(
        serde_json::from_str::<LayerIntent>("\"display\"").unwrap(),
        LayerIntent::Display
    );
    assert_eq!(
        serde_json::from_str::<LayerIntent>("\"print\"").unwrap(),
        LayerIntent::Print
    );
    assert!(serde_json::from_str::<LayerIntent>("\"export\"").is_err());
}

#[test]
fn pdf_default_vs_intent_usage_matches_pdfjs_group_states() {
    let (mut doc, catalog_id, _) = make_base_doc();
    let print_only = add_ocg(&mut doc, "PrintOnly", Some("OFF"), Some("ON"));
    let screen_only = add_ocg(&mut doc, "ScreenOnly", Some("ON"), Some("OFF"));
    let default_off_print_on = add_ocg(&mut doc, "DefaultOff", Some("OFF"), Some("ON"));
    let conflict_on_off = add_ocg(&mut doc, "Conflict", Some("ON"), Some("ON"));
    let plain_on = add_ocg(&mut doc, "PlainOn", None, None);

    doc.get_dictionary_mut(catalog_id).unwrap().set(
        "OCProperties",
        dictionary! {
            "OCGs" => vec![
                Object::Reference(print_only),
                Object::Reference(screen_only),
                Object::Reference(default_off_print_on),
                Object::Reference(conflict_on_off),
                Object::Reference(plain_on),
            ],
            "D" => dictionary! {
                "BaseState" => "ON",
                "ON" => vec![
                    Object::Reference(print_only),
                    Object::Reference(screen_only),
                    Object::Reference(conflict_on_off),
                ],
                "OFF" => vec![
                    Object::Reference(default_off_print_on),
                    Object::Reference(conflict_on_off),
                ],
                "AS" => vec![
                    Object::Dictionary(dictionary! {
                        "Event" => "Print",
                        "Category" => vec![Object::Name(b"Print".to_vec())],
                        "OCGs" => vec![
                            Object::Reference(print_only),
                            Object::Reference(screen_only),
                            Object::Reference(default_off_print_on),
                        ],
                    }),
                    Object::Dictionary(dictionary! {
                        "Event" => "View",
                        "Category" => vec![Object::Name(b"View".to_vec())],
                        "OCGs" => vec![
                            Object::Reference(print_only),
                            Object::Reference(screen_only),
                            Object::Reference(default_off_print_on),
                        ],
                    }),
                ],
                "RBGroups" => vec![Object::Array(vec![
                    Object::Reference(print_only),
                    Object::Reference(screen_only),
                ])],
            },
        },
    );

    // 1. pdf-default (display and print must be identical: pure /BaseState -> /ON -> /OFF).
    for intent in [LayerIntent::Display, LayerIntent::Print] {
        let layers = ResolvedLayers::from_document(
            &doc,
            catalog_id,
            LayerConfig::new(LayerPolicy::PdfDefault, intent),
        )
        .unwrap()
        .unwrap();
        assert_eq!(layers.ocgs().len(), 5);
        assert!(layers.is_ocg_visible(print_only));
        assert!(layers.is_ocg_visible(screen_only));
        assert!(!layers.is_ocg_visible(default_off_print_on));
        assert!(!layers.is_ocg_visible(conflict_on_off));
        assert!(layers.is_ocg_visible(plain_on));
    }

    // 2. intent-usage + display: PrintOnly suppressed by ViewState /OFF; ScreenOnly stays ON.
    let display = ResolvedLayers::from_document(
        &doc,
        catalog_id,
        LayerConfig::new(LayerPolicy::IntentUsage, LayerIntent::Display),
    )
    .unwrap()
    .unwrap();
    assert!(!display.is_ocg_visible(print_only));
    assert!(display.is_ocg_visible(screen_only));
    assert!(!display.is_ocg_visible(default_off_print_on));
    assert!(!display.is_ocg_visible(conflict_on_off));
    assert!(display.is_ocg_visible(plain_on));

    // 3. intent-usage + print: ScreenOnly suppressed by PrintState /OFF;
    //    PrintOnly stays ON; DefaultOff stays OFF (matches PDF.js OptionalContentGroup.visible).
    let print = ResolvedLayers::from_document(
        &doc,
        catalog_id,
        LayerConfig::new(LayerPolicy::IntentUsage, LayerIntent::Print),
    )
    .unwrap()
    .unwrap();
    assert!(print.is_ocg_visible(print_only));
    assert!(!print.is_ocg_visible(screen_only));
    assert!(!print.is_ocg_visible(default_off_print_on));
    assert!(!print.is_ocg_visible(conflict_on_off));
    assert!(print.is_ocg_visible(plain_on));
}

#[test]
fn base_state_off_and_indirect_usage_resolve_accurately() {
    let (mut doc, catalog_id, _) = make_base_doc();
    let indirect_state = doc.add_object(Object::Name(b"OFF".to_vec()));
    let indirect_view = doc.add_object(dictionary! { "ViewState" => indirect_state });
    let indirect_usage = doc.add_object(dictionary! { "View" => indirect_view });
    let ocg_a = doc.add_object(dictionary! {
        "Type" => "OCG",
        "Name" => Object::string_literal("A"),
        "Usage" => indirect_usage,
    });
    let ocg_b = add_ocg(&mut doc, "B", None, None);

    let on_array = doc.add_object(Object::Array(vec![Object::Reference(ocg_a)]));
    let d_obj = doc.add_object(dictionary! {
        "BaseState" => "OFF",
        "ON" => on_array,
    });
    let oc_props = doc.add_object(dictionary! {
        "OCGs" => vec![Object::Reference(ocg_a), Object::Reference(ocg_b)],
        "D" => d_obj,
    });
    doc.get_dictionary_mut(catalog_id)
        .unwrap()
        .set("OCProperties", oc_props);

    let pdf_def = ResolvedLayers::from_document(
        &doc,
        catalog_id,
        LayerConfig::new(LayerPolicy::PdfDefault, LayerIntent::Display),
    )
    .unwrap()
    .unwrap();
    assert!(pdf_def.is_ocg_visible(ocg_a));
    assert!(!pdf_def.is_ocg_visible(ocg_b));

    let display = ResolvedLayers::from_document(
        &doc,
        catalog_id,
        LayerConfig::new(LayerPolicy::IntentUsage, LayerIntent::Display),
    )
    .unwrap()
    .unwrap();
    assert!(!display.is_ocg_visible(ocg_a));
    assert!(!display.is_ocg_visible(ocg_b));
}

#[test]
fn ocmd_policies_and_ve_expressions_evaluate_exact_truth_tables() {
    let (mut doc, catalog_id, _) = make_base_doc();
    let on1 = add_ocg(&mut doc, "On1", None, None);
    let on2 = add_ocg(&mut doc, "On2", None, None);
    let off1 = add_ocg(&mut doc, "Off1", None, None);
    let off2 = add_ocg(&mut doc, "Off2", None, None);
    let unregistered = add_ocg(&mut doc, "Unregistered", None, None);

    doc.get_dictionary_mut(catalog_id).unwrap().set(
        "OCProperties",
        dictionary! {
            "OCGs" => vec![
                Object::Reference(on1),
                Object::Reference(on2),
                Object::Reference(off1),
                Object::Reference(off2),
            ],
            "D" => dictionary! {
                "BaseState" => "ON",
                "OFF" => vec![Object::Reference(off1), Object::Reference(off2)],
            },
        },
    );

    let layers = ResolvedLayers::from_document(&doc, catalog_id, LayerConfig::default())
        .unwrap()
        .unwrap();

    // Policy matrix over [on1, off1] (mixed), [on1, on2] (all on), [off1, off2] (all off).
    let eval_p = |doc: &Document, ids: &[ObjectId], policy: Option<&str>| -> bool {
        let mut dict = dictionary! {
            "Type" => "OCMD",
            "OCGs" => ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
        };
        if let Some(p) = policy {
            dict.set("P", p);
        }
        layers
            .is_oc_visible(doc, &Object::Dictionary(dict))
            .unwrap()
    };

    // Default policy (AnyOn)
    assert!(eval_p(&doc, &[on1, off1], None));
    assert!(!eval_p(&doc, &[off1, off2], None));
    // Explicit AnyOn
    assert!(eval_p(&doc, &[on1, off1], Some("AnyOn")));
    assert!(!eval_p(&doc, &[off1, off2], Some("AnyOn")));
    // AllOn
    assert!(eval_p(&doc, &[on1, on2], Some("AllOn")));
    assert!(!eval_p(&doc, &[on1, off1], Some("AllOn")));
    // AnyOff
    assert!(eval_p(&doc, &[on1, off1], Some("AnyOff")));
    assert!(!eval_p(&doc, &[on1, on2], Some("AnyOff")));
    // AllOff
    assert!(eval_p(&doc, &[off1, off2], Some("AllOff")));
    assert!(!eval_p(&doc, &[on1, off1], Some("AllOff")));
    // Empty / unregistered -> visible (no restriction)
    assert!(eval_p(&doc, &[], Some("AllOff")));
    assert!(eval_p(&doc, &[unregistered], Some("AllOff")));

    // Single OCG reference (not wrapped in array)
    let single_off = Object::Dictionary(dictionary! {
        "Type" => "OCMD",
        "OCGs" => off1,
        "P" => "AllOn",
    });
    assert!(!layers.is_oc_visible(&doc, &single_off).unwrap());
    let single_off_inverted = Object::Dictionary(dictionary! {
        "Type" => "OCMD",
        "OCGs" => off1,
        "P" => "AllOff",
    });
    assert!(layers.is_oc_visible(&doc, &single_off_inverted).unwrap());

    // /VE takes precedence over /OCGs and /P.
    let ve_not_off = Object::Dictionary(dictionary! {
        "Type" => "OCMD",
        "OCGs" => vec![Object::Reference(off1)],
        "P" => "AllOn",
        "VE" => vec![Object::Name(b"Not".to_vec()), Object::Reference(off1)],
    });
    assert!(layers.is_oc_visible(&doc, &ve_not_off).unwrap());

    // Nested: And(on1, Or(off1, Not(off2))) == true && (false || !false) == true
    let ve_nested_true = Object::Dictionary(dictionary! {
        "Type" => "OCMD",
        "VE" => vec![
            Object::Name(b"And".to_vec()),
            Object::Reference(on1),
            Object::Array(vec![
                Object::Name(b"Or".to_vec()),
                Object::Reference(off1),
                Object::Array(vec![
                    Object::Name(b"Not".to_vec()),
                    Object::Reference(off2),
                ]),
            ]),
        ],
    });
    assert!(layers.is_oc_visible(&doc, &ve_nested_true).unwrap());

    // Nested: And(on1, Not(on2)) == false
    let ve_nested_false = Object::Dictionary(dictionary! {
        "Type" => "OCMD",
        "VE" => vec![
            Object::Name(b"And".to_vec()),
            Object::Reference(on1),
            Object::Array(vec![
                Object::Name(b"Not".to_vec()),
                Object::Reference(on2),
            ]),
        ],
    });
    assert!(!layers.is_oc_visible(&doc, &ve_nested_false).unwrap());
}

#[test]
fn apply_slice_layers_promotes_direct_property_ocmds_and_walks_nested_containers() {
    let (mut doc, catalog_id, page_id) = make_base_doc();
    let ocg_view_off = add_ocg(&mut doc, "ViewOff", Some("OFF"), Some("ON"));
    let ocg_always_on = add_ocg(&mut doc, "AlwaysOn", Some("ON"), Some("ON"));

    doc.get_dictionary_mut(catalog_id).unwrap().set(
        "OCProperties",
        dictionary! {
            "OCGs" => vec![Object::Reference(ocg_view_off), Object::Reference(ocg_always_on)],
            "D" => dictionary! { "BaseState" => "ON" },
        },
    );

    // Indirect OCMD with /VE: Not(ocg_view_off) -> visible in Display, hidden in Print.
    let indirect_ve_ocmd = doc.add_object(dictionary! {
        "Type" => "OCMD",
        "VE" => vec![Object::Name(b"Not".to_vec()), Object::Reference(ocg_view_off)],
    });

    // Deep nested Form -> Form -> Image with direct OCMD /OC and direct /Properties OCMD
    // plus a property literally named /OC and a non-OC tagged-PDF property /MC0.
    let leaf_img = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1,
            "Height" => 1,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "OC" => dictionary! {
                "Type" => "OCMD",
                "OCGs" => vec![Object::Reference(ocg_view_off)],
                "P" => "AllOn",
            },
        },
        vec![255, 0, 0],
    ));
    let inner_form = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 50.into(), 50.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Im0" => leaf_img },
                "Properties" => dictionary! {
                    "OC" => dictionary! {
                        "OCGs" => vec![Object::Reference(ocg_view_off)],
                        "P" => "AllOn",
                    },
                    "DirectVisible" => dictionary! {
                        "Type" => "OCMD",
                        "OCGs" => vec![Object::Reference(ocg_always_on)],
                        "P" => "AllOn",
                    },
                    "MC0" => dictionary! { "MCID" => 0_i64 },
                },
            },
        },
        b"/OC /OC BDC /Im0 Do EMC".to_vec(),
    ));
    let outer_form = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "OC" => indirect_ve_ocmd,
            "Resources" => dictionary! {
                "XObject" => dictionary! { "FmInner" => inner_form },
            },
        },
        b"/FmInner Do".to_vec(),
    ));

    // SoftMask /G Form carrying an indirect OCMD, and Tiling Pattern carrying a direct OCMD.
    let smask_ocmd = doc.add_object(dictionary! {
        "Type" => "OCMD",
        "OCGs" => vec![Object::Reference(ocg_view_off)],
        "P" => "AllOn",
    });
    let smask_form = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
            "OC" => smask_ocmd,
        },
        b"".to_vec(),
    ));
    let pattern = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "Pattern",
            "PatternType" => 1_i64,
            "PaintType" => 1_i64,
            "TilingType" => 1_i64,
            "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            "XStep" => 10_i64,
            "YStep" => 10_i64,
            "Resources" => dictionary! {
                "Properties" => dictionary! {
                    "PatOc" => dictionary! {
                        "Type" => "OCMD",
                        "OCGs" => vec![Object::Reference(ocg_view_off)],
                        "P" => "AllOn",
                    },
                },
            },
        },
        b"".to_vec(),
    ));

    // Surviving annotation with /AP /N Form that has an inner direct OCMD, plus a hidden annotation.
    let ap_form = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
            "Resources" => dictionary! {
                "Properties" => dictionary! {
                    "ApOc" => dictionary! {
                        "Type" => "OCMD",
                        "OCGs" => vec![Object::Reference(ocg_view_off)],
                        "P" => "AllOn",
                    },
                },
            },
        },
        b"".to_vec(),
    ));
    let visible_annot = Object::Dictionary(dictionary! {
        "Subtype" => "Square",
        "Rect" => vec![0.into(), 0.into(), 20.into(), 20.into()],
        "OC" => ocg_always_on,
        "AP" => dictionary! { "N" => ap_form },
    });
    let hidden_annot = Object::Dictionary(dictionary! {
        "Subtype" => "Square",
        "Rect" => vec![30.into(), 0.into(), 50.into(), 20.into()],
        "OC" => ocg_view_off,
    });

    {
        let page = doc.get_dictionary_mut(page_id).unwrap();
        page.set(
            "Resources",
            dictionary! {
                "XObject" => dictionary! { "FmOuter" => outer_form },
                "ExtGState" => dictionary! {
                    "GS1" => dictionary! {
                        "SMask" => dictionary! { "S" => "Alpha", "G" => smask_form },
                    },
                },
                "Pattern" => dictionary! { "P1" => pattern },
            },
        );
        page.set("Annots", vec![visible_annot, hidden_annot]);
    }

    let summary = apply_slice_layers(
        &mut doc,
        catalog_id,
        page_id,
        LayerConfig::new(LayerPolicy::IntentUsage, LayerIntent::Display),
    )
    .unwrap();

    assert!(summary.has_oc_properties);
    assert_eq!(summary.total_ocgs, 2);
    assert_eq!(summary.hidden_annotations, 1);
    assert_eq!(summary.rewritten_ocmds, 2);
    assert_eq!(summary.promoted_direct_ocmds, 4);

    // /Annots retains only the visible annotation with /OC stripped.
    let annots = doc
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Annots")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(annots.len(), 1);
    assert!(!annots[0].as_dict().unwrap().has(b"OC"));

    // /Usage was stripped from OCGs.
    assert!(!doc.get_dictionary(ocg_view_off).unwrap().has(b"Usage"));
    assert!(!doc.get_dictionary(ocg_always_on).unwrap().has(b"Usage"));

    // Indirect /VE OCMD (Not(ocg_view_off) == true in Display) was rewritten to /OCGs [].
    let rewritten_ve = doc.get_dictionary(indirect_ve_ocmd).unwrap();
    assert!(!rewritten_ve.has(b"VE"));
    assert_eq!(
        rewritten_ve.get(b"OCGs").unwrap().as_array().unwrap().len(),
        0
    );

    // SoftMask indirect OCMD (AllOn [ocg_view_off] == false in Display) points to gate_off.
    let rewritten_smask = doc.get_dictionary(smask_ocmd).unwrap();
    let gate_ref = rewritten_smask.get(b"OCGs").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();

    // Direct OCMD on leaf_img /OC was rewritten to indirect ref to gate_off.
    let img_stream = doc.get_object(leaf_img).unwrap().as_stream().unwrap();
    assert_eq!(
        img_stream.dict.get(b"OC").unwrap().as_reference().unwrap(),
        gate_ref
    );

    // Direct OCMDs in inner_form /Properties were promoted to indirect references,
    // while non-OC /MC0 was preserved untouched!
    let inner_stream = doc.get_object(inner_form).unwrap().as_stream().unwrap();
    let inner_props = inner_stream
        .dict
        .get(b"Resources")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"Properties")
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(
        inner_props.get(b"OC").unwrap().as_reference().unwrap(),
        gate_ref
    );
    let direct_vis_ref = inner_props
        .get(b"DirectVisible")
        .unwrap()
        .as_reference()
        .unwrap();
    assert_eq!(
        doc.get_dictionary(direct_vis_ref)
            .unwrap()
            .get(b"OCGs")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        inner_props
            .get(b"MC0")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"MCID")
            .unwrap()
            .as_i64()
            .unwrap(),
        0
    );

    // Pattern and AP Form direct OCMDs were also promoted to gate_ref.
    for stream_id in [pattern, ap_form] {
        let props = doc
            .get_object(stream_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .dict
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Properties")
            .unwrap()
            .as_dict()
            .unwrap();
        let (_, val) = props.iter().next().unwrap();
        assert_eq!(val.as_reference().unwrap(), gate_ref);
    }

    // Catalog /OCProperties /D /OFF includes both ocg_view_off and gate_ref.
    let oc_d = doc
        .get_dictionary(catalog_id)
        .unwrap()
        .get(b"OCProperties")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"D")
        .unwrap()
        .as_dict()
        .unwrap();
    let off_ids: HashSet<ObjectId> = oc_d
        .get(b"OFF")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o.as_reference().unwrap())
        .collect();
    assert!(off_ids.contains(&ocg_view_off));
    assert!(off_ids.contains(&gate_ref));
    assert!(!off_ids.contains(&ocg_always_on));
}

#[test]
fn rejects_unsupported_or_ambiguous_policies_explicitly() {
    // 1. Missing /D in /OCProperties
    {
        let (mut doc, catalog_id, page_id) = make_base_doc();
        let ocg = add_ocg(&mut doc, "L1", None, None);
        doc.get_dictionary_mut(catalog_id).unwrap().set(
            "OCProperties",
            dictionary! { "OCGs" => vec![Object::Reference(ocg)] },
        );
        let err =
            apply_slice_layers(&mut doc, catalog_id, page_id, LayerConfig::default()).unwrap_err();
        assert_error_code(err, NativeErrorCode::InvalidRequest);
    }

    // 2. Missing /OCGs when /BaseState is /OFF
    {
        let (mut doc, catalog_id, page_id) = make_base_doc();
        doc.get_dictionary_mut(catalog_id).unwrap().set(
            "OCProperties",
            dictionary! { "D" => dictionary! { "BaseState" => "OFF" } },
        );
        let err =
            apply_slice_layers(&mut doc, catalog_id, page_id, LayerConfig::default()).unwrap_err();
        assert_error_code(err, NativeErrorCode::InvalidRequest);
    }

    // 3. Unknown /BaseState
    {
        let (mut doc, catalog_id, page_id) = make_base_doc();
        let ocg = add_ocg(&mut doc, "L1", None, None);
        doc.get_dictionary_mut(catalog_id).unwrap().set(
            "OCProperties",
            dictionary! {
                "OCGs" => vec![Object::Reference(ocg)],
                "D" => dictionary! { "BaseState" => "Maybe" },
            },
        );
        let err =
            apply_slice_layers(&mut doc, catalog_id, page_id, LayerConfig::default()).unwrap_err();
        assert_error_code(err, NativeErrorCode::InvalidRequest);
    }

    // 4. Unknown /OCMD /P policy
    {
        let (mut doc, catalog_id, page_id) = make_base_doc();
        let ocg = add_ocg(&mut doc, "L1", None, None);
        doc.get_dictionary_mut(catalog_id).unwrap().set(
            "OCProperties",
            dictionary! {
                "OCGs" => vec![Object::Reference(ocg)],
                "D" => dictionary! { "BaseState" => "ON" },
            },
        );
        let bad_ocmd = doc.add_object(dictionary! {
            "Type" => "OCMD",
            "OCGs" => vec![Object::Reference(ocg)],
            "P" => "Xor",
        });
        doc.get_dictionary_mut(page_id).unwrap().set(
            "Resources",
            dictionary! { "Properties" => dictionary! { "Bad" => bad_ocmd } },
        );
        let err =
            apply_slice_layers(&mut doc, catalog_id, page_id, LayerConfig::default()).unwrap_err();
        assert_error_code(err, NativeErrorCode::InvalidRequest);
    }

    // 5. Unsupported /VE operator and wrong /Not arity
    for ve_array in [
        vec![Object::Name(b"Xor".to_vec()), Object::Reference((4, 0))],
        vec![
            Object::Name(b"Not".to_vec()),
            Object::Reference((4, 0)),
            Object::Reference((4, 0)),
        ],
        vec![Object::Name(b"And".to_vec())],
    ] {
        let (mut doc, catalog_id, page_id) = make_base_doc();
        let ocg = add_ocg(&mut doc, "L1", None, None);
        assert_eq!(ocg, (4, 0));
        doc.get_dictionary_mut(catalog_id).unwrap().set(
            "OCProperties",
            dictionary! {
                "OCGs" => vec![Object::Reference(ocg)],
                "D" => dictionary! { "BaseState" => "ON" },
            },
        );
        let bad_ve = doc.add_object(dictionary! {
            "Type" => "OCMD",
            "VE" => ve_array,
        });
        doc.get_dictionary_mut(page_id).unwrap().set(
            "Annots",
            vec![Object::Dictionary(dictionary! {
                "Subtype" => "Square",
                "OC" => bad_ve,
            })],
        );
        let err =
            apply_slice_layers(&mut doc, catalog_id, page_id, LayerConfig::default()).unwrap_err();
        assert_error_code(err, NativeErrorCode::InvalidRequest);
    }

    // 6. Cyclic /OCProperties reference
    {
        let (mut doc, catalog_id, page_id) = make_base_doc();
        let cycle_id = doc.new_object_id();
        doc.set_object(cycle_id, Object::Reference(cycle_id));
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("OCProperties", cycle_id);
        let err =
            apply_slice_layers(&mut doc, catalog_id, page_id, LayerConfig::default()).unwrap_err();
        assert_error_code(err, NativeErrorCode::InvalidRequest);
    }

    // 7. Excessive /VE nesting depth -> TooLarge
    {
        let (mut doc, catalog_id, page_id) = make_base_doc();
        let ocg = add_ocg(&mut doc, "L1", None, None);
        doc.get_dictionary_mut(catalog_id).unwrap().set(
            "OCProperties",
            dictionary! {
                "OCGs" => vec![Object::Reference(ocg)],
                "D" => dictionary! { "BaseState" => "ON" },
            },
        );
        let mut expr = Object::Reference(ocg);
        for _ in 0..70 {
            expr = Object::Array(vec![Object::Name(b"Not".to_vec()), expr]);
        }
        let deep_ve = doc.add_object(dictionary! {
            "Type" => "OCMD",
            "VE" => expr,
        });
        doc.get_dictionary_mut(page_id).unwrap().set(
            "Resources",
            dictionary! { "Properties" => dictionary! { "Deep" => deep_ve } },
        );
        let err =
            apply_slice_layers(&mut doc, catalog_id, page_id, LayerConfig::default()).unwrap_err();
        assert_error_code(err, NativeErrorCode::TooLarge);
    }
}

#[test]
fn absent_oc_properties_neutralizes_stray_all_off_ocmd_for_hayro() {
    let (mut doc, catalog_id, page_id) = make_base_doc();
    let orphan_ocg = add_ocg(&mut doc, "Orphan", None, None);
    let stray_ocmd = doc.add_object(dictionary! {
        "Type" => "OCMD",
        "OCGs" => vec![Object::Reference(orphan_ocg)],
        "P" => "AllOff",
    });
    doc.get_dictionary_mut(page_id).unwrap().set(
        "Resources",
        dictionary! { "Properties" => dictionary! { "Stray" => stray_ocmd } },
    );

    let summary =
        apply_slice_layers(&mut doc, catalog_id, page_id, LayerConfig::default()).unwrap();
    assert!(!summary.has_oc_properties);
    assert_eq!(summary.rewritten_ocmds, 1);

    // Neutralized to /OCGs [] so hayro renders it visible (matching PDF.js).
    let rewritten = doc.get_dictionary(stray_ocmd).unwrap();
    assert_eq!(rewritten.get(b"OCGs").unwrap().as_array().unwrap().len(), 0);
}
