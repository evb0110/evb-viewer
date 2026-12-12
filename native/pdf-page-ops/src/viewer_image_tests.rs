use super::*;
use lopdf::dictionary;

fn make_single_page_pdf(
    content: &[u8],
    xobjects: Dictionary,
    extra_resources: Option<Dictionary>,
    extra_page: Option<Dictionary>,
) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let mut resources = extra_resources.unwrap_or_default();
    if !xobjects.is_empty() {
        resources.set("XObject", Object::Dictionary(xobjects));
    }
    let mut page_dict = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => Object::Dictionary(resources),
        "Contents" => content_id,
    };
    if let Some(extra) = extra_page {
        for (k, v) in extra {
            page_dict.set(k, v);
        }
    }
    let page_id = doc.add_object(page_dict);
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).expect("save synthetic PDF");
    bytes
}

fn read_list(bytes: &[u8], number: u32) -> Result<Vec<u8>> {
    let (pdf, page) = crate::load_viewer_page_source(bytes, bytes.len() as u64, number)?;
    crate::scan_cleanup_pdf::viewer::viewer_program(&pdf, page)
}
fn decode(bytes: &[u8], request: &[u8], output: &mut impl Write) -> Result<DecodePageImageReport> {
    decode_page_image(bytes, bytes.len() as u64, request, output)
}

#[test]
fn interleaves_image_xobject_with_vector_paths_and_clips_and_decodes_rgba8() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    // 2x2 DeviceRGB pixels: red, green / blue, white
    let img_pixels: Vec<u8> = vec![
        255, 0, 0, 0, 255, 0, // row 0 (top)
        0, 0, 255, 255, 255, 255, // row 1 (bottom)
    ];
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 2,
            "Height" => 2,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Interpolate" => true,
        },
        img_pixels,
    ));
    let content = b"0.9 0.9 0.9 rg 0 0 200 100 re f q 10 10 180 80 re W n 100 0 0 50 20 25 cm /Im0 Do Q 1 0 0 RG 2 w 10 10 180 80 re S";
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => dictionary! {
            "XObject" => dictionary! { "Im0" => img_id },
        },
        "Contents" => content_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).unwrap();

    let source = &pdf_bytes;
    let dl_json = read_list(source, 1).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&dl_json).unwrap();
    let cmds = value.as_array().expect("display list array");

    // Verify exact interleaving: fill rect -> save -> clip -> image -> restore -> stroke rect
    let ops: Vec<&str> = cmds.iter().map(|c| c["op"].as_str().unwrap()).collect();
    assert_eq!(
        ops,
        vec![
            "setFillColor",
            "paint",
            "save",
            "paint",
            "image",
            "restore",
            "setStrokeColor",
            "setLineWidth",
            "paint",
        ]
    );
    assert_eq!(cmds[4]["resource"], "Im0");
    assert_eq!(cmds[4]["width"], 2);
    assert_eq!(cmds[4]["height"], 2);
    assert_eq!(cmds[4]["interpolate"], true);
    assert!(cmds[4].get("mask").is_none());
    assert_eq!(
        cmds[4]["matrix"],
        serde_json::json!([100.0, 0.0, 0.0, 50.0, 20.0, 25.0])
    );

    // Decode the same resource through the raw RGBA8 sink.
    let mut rgba = Vec::new();
    let req = serde_json::to_vec(&serde_json::json!({
        "pageNumber": 1,
        "resource": "Im0",
        "maxPixels": 100
    }))
    .unwrap();
    let report = decode(source, &req, &mut rgba).unwrap();
    assert_eq!(
        report,
        DecodePageImageReport::Decoded {
            format: "rgba8",
            width: 2,
            height: 2,
            byte_length: 16,
            is_mask: false,
            has_alpha: false,
            interpolate: true,
            compatibility: SampleCompatibility::Exact,
        }
    );
    assert_eq!(
        rgba,
        vec![
            255, 0, 0, 255, 0, 255, 0, 255, // row 0
            0, 0, 255, 255, 255, 255, 255, 255, // row 1
        ]
    );
}

#[test]
fn decodes_stencil_image_mask_with_fill_color_sync_and_decode_inversion() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    // 4x1 1-bit stencil: bits 0, 1, 0, 1 = 0b0101_0000 = 0x50
    let mask_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "ImageMask" => true,
            "Width" => 4,
            "Height" => 1,
            "BitsPerComponent" => 1,
        },
        vec![0x50],
    ));
    // Inverted stencil (/Decode [1 0]): bits 0, 1, 0, 1 = 0x50 -> pixels 1 and 3 paint
    let inv_mask_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "ImageMask" => true,
            "Width" => 4,
            "Height" => 1,
            "BitsPerComponent" => 1,
            "Decode" => vec![1.into(), 0.into()],
        },
        vec![0x50],
    ));
    let content = b"1 0 0 rg q 40 0 0 10 0 0 cm /M0 Do Q 0 0 1 rg q 40 0 0 10 50 0 cm /M1 Do Q";
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => dictionary! {
            "XObject" => dictionary! { "M0" => mask_id, "M1" => inv_mask_id },
        },
        "Contents" => content_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).unwrap();

    let source = &pdf_bytes;
    let dl_json = read_list(source, 1).unwrap();
    let cmds: serde_json::Value = serde_json::from_slice(&dl_json).unwrap();
    let arr = cmds.as_array().unwrap();
    assert_eq!(
        arr[0],
        serde_json::json!({"op": "setFillColor", "rgb": [255, 0, 0]})
    );
    assert_eq!(arr[1]["op"], "image");
    assert_eq!(arr[1]["resource"], "M0");
    assert_eq!(arr[1]["mask"], true);
    assert_eq!(
        arr[2],
        serde_json::json!({"op": "setFillColor", "rgb": [0, 0, 255]})
    );
    assert_eq!(arr[3]["op"], "image");
    assert_eq!(arr[3]["resource"], "M1");
    assert_eq!(arr[3]["mask"], true);

    let mut rgba0 = Vec::new();
    let req0 = br#"{"pageNumber":1,"resource":"M0"}"#;
    let rep0 = decode(source, req0, &mut rgba0).unwrap();
    assert!(matches!(
        rep0,
        DecodePageImageReport::Decoded {
            is_mask: true,
            has_alpha: true,
            byte_length: 16,
            ..
        }
    ));
    // Default Decode [0 1]: bit 0 paints (alpha 255), bit 1 masked (alpha 0)
    assert_eq!(
        rgba0,
        vec![
            255, 255, 255, 255, // bit 0
            255, 255, 255, 0, // bit 1
            255, 255, 255, 255, // bit 0
            255, 255, 255, 0, // bit 1
        ]
    );

    let mut rgba1 = Vec::new();
    let req1 = br#"{"pageNumber":1,"resource":"M1"}"#;
    let _rep1 = decode(source, req1, &mut rgba1).unwrap();
    // Inverted Decode [1 0]: bit 1 paints (alpha 255), bit 0 masked (alpha 0)
    assert_eq!(
        rgba1,
        vec![
            255, 255, 255, 0, // bit 0
            255, 255, 255, 255, // bit 1
            255, 255, 255, 0, // bit 0
            255, 255, 255, 255, // bit 1
        ]
    );
}

#[test]
fn decodes_8bit_smask_and_indexed_palette() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    // 2x1 Indexed over DeviceRGB: index 0 -> (10,20,30), index 1 -> (200,150,100)
    let palette = vec![10, 20, 30, 200, 150, 100];
    let smask_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 2,
            "Height" => 1,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        vec![64, 192],
    ));
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 2,
            "Height" => 1,
            "ColorSpace" => vec![
                Object::Name(b"Indexed".to_vec()),
                Object::Name(b"DeviceRGB".to_vec()),
                Object::Integer(1),
                Object::String(palette, lopdf::StringFormat::Literal),
            ],
            "BitsPerComponent" => 8,
            "SMask" => smask_id,
        },
        vec![0, 1],
    ));
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"q 20 0 0 10 0 0 cm /Idx0 Do Q".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Resources" => dictionary! {
            "XObject" => dictionary! { "Idx0" => img_id },
        },
        "Contents" => content_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).unwrap();

    let source = &pdf_bytes;
    let dl_json = read_list(source, 1).unwrap();
    assert_ne!(dl_json, b"null");

    let mut rgba = Vec::new();
    let report = decode(source, br#"{"pageNumber":1,"resource":"Idx0"}"#, &mut rgba).unwrap();
    assert!(matches!(
        report,
        DecodePageImageReport::Decoded {
            width: 2,
            height: 1,
            has_alpha: true,
            is_mask: false,
            ..
        }
    ));
    assert_eq!(rgba, vec![10, 20, 30, 64, 200, 150, 100, 192]);
}

#[test]
fn fails_closed_for_unsupported_constructs_and_writes_zero_bytes() {
    let build_with_img = |dict: Dictionary, data: Vec<u8>, extra_content: &[u8]| -> Vec<u8> {
        let mut d = Document::with_version("1.7");
        let pages_id = d.new_object_id();
        let img_id = d.add_object(Stream::new(dict, data));
        let content_id = d.add_object(Stream::new(dictionary! {}, extra_content.to_vec()));
        let page_id = d.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
            "Contents" => content_id,
        });
        d.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let cat_id = d.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        d.trailer.set("Root", cat_id);
        let mut out = Vec::new();
        d.save_to(&mut out).unwrap();
        out
    };

    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "DeviceCMYK",
            build_with_img(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Image",
                    "Width" => 1, "Height" => 1,
                    "ColorSpace" => "DeviceCMYK", "BitsPerComponent" => 8,
                },
                vec![0, 0, 0, 255],
                b"q 10 0 0 10 0 0 cm /Im0 Do Q",
            ),
        ),
        (
            "Non-isolated transparency group",
            build_with_img(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Form",
                    "Group" => dictionary! {"S"=>"Transparency"},
                    "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                },
                b"0 0 10 10 re f".to_vec(),
                b"q /Im0 Do Q",
            ),
        ),
        (
            "Color-key Mask",
            build_with_img(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Image",
                    "Width" => 1, "Height" => 1,
                    "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
                    "Mask" => vec![0.into(), 0.into(), 0.into(), 0.into(), 0.into(), 0.into()],
                },
                vec![0, 0, 0],
                b"q 10 0 0 10 0 0 cm /Im0 Do Q",
            ),
        ),
        (
            "LZWDecode filter",
            build_with_img(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Image",
                    "Width" => 1, "Height" => 1,
                    "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
                    "Filter" => "LZWDecode",
                },
                vec![0],
                b"q 10 0 0 10 0 0 cm /Im0 Do Q",
            ),
        ),
        (
            "OC optional content on image",
            build_with_img(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Image",
                    "Width" => 1, "Height" => 1,
                    "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
                    "OC" => dictionary! { "Type" => "OCG", "Name" => "Layer1" },
                },
                vec![128],
                b"q 10 0 0 10 0 0 cm /Im0 Do Q",
            ),
        ),
        (
            "Missing font alongside image",
            build_with_img(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Image",
                    "Width" => 1, "Height" => 1,
                    "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
                },
                vec![128],
                b"q 10 0 0 10 0 0 cm /Im0 Do Q BT /F1 12 Tf (visible) Tj ET",
            ),
        ),
        (
            "Do inside active path object",
            build_with_img(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Image",
                    "Width" => 1, "Height" => 1,
                    "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
                },
                vec![128],
                b"0 0 10 10 re /Im0 Do f",
            ),
        ),
    ];

    for (label, pdf_bytes) in cases {
        let source = &pdf_bytes;
        let dl = read_list(source, 1).unwrap();
        assert_eq!(dl, b"null", "display list must decline {label}");

        // For image-level failures, decode op must also fail closed with 0 bytes written.
        if !matches!(
            label,
            "Missing font alongside image" | "Do inside active path object"
        ) {
            let mut sink = Vec::new();
            let report =
                decode(source, br#"{"pageNumber":1,"resource":"Im0"}"#, &mut sink).unwrap();
            assert!(
                matches!(report, DecodePageImageReport::Unsupported { .. }),
                "decode must decline {label}, got {report:?}"
            );
            assert!(sink.is_empty(), "decode must write 0 bytes for {label}");
        }
    }

    // Non-identity ExtGState (ca = 0.5) must decline.
    let pdf_alpha_gs = make_single_page_pdf(
        b"/GS0 gs 0 0 10 10 re f",
        dictionary! {},
        Some(dictionary! {
            "Font" => dictionary! { "F1" => dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"} },
            "ExtGState" => dictionary! {
                "GS0" => dictionary! { "Type" => "ExtGState", "ca" => 0.5 },
            },
        }),
        None,
    );
    let source = &pdf_alpha_gs;
    assert_eq!(read_list(source, 1).unwrap(), b"null");
}

#[test]
fn allows_invisible_ocr_text_layer_and_identity_ext_g_state() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 2,
            "Height" => 1,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        vec![0, 255],
    ));
    let content = b"/GS0 gs q 200 0 0 100 0 0 cm /Im0 Do Q BT 3 Tr /F1 12 Tf 1 0 0 1 10 20 Tm (OCR word) Tj [(a) -10 (b)] TJ ET";
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Im0" => img_id },
                "Font" => dictionary! { "F1" => dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"} },
                "ExtGState" => dictionary! {
                    "GS0" => dictionary! {
                        "Type" => "ExtGState",
                        "CA" => 1,
                        "ca" => 1,
                        "BM" => "Normal",
                        "SMask" => "None",
                    },
                },
            },
            "Contents" => content_id,
        });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).unwrap();

    let source = &pdf_bytes;
    let dl_json = read_list(source, 1).unwrap();
    let cmds: serde_json::Value = serde_json::from_slice(&dl_json).unwrap();
    let arr = cmds.as_array().expect("admitted OCR scan");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["op"], "image");
    assert_eq!(arr[0]["resource"], "Im0");
}

#[test]
fn enforces_max_pixels_budget_before_writing_sink() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 10,
            "Height" => 10,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        vec![128; 100],
    ));
    let content_id = doc.add_object(Stream::new(dictionary! {}, b"/Im0 Do".to_vec()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
        "Contents" => content_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let cat_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat_id);
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).unwrap();

    let source = &pdf_bytes;
    let mut sink = Vec::new();
    let err = decode(
        source,
        br#"{"pageNumber":1,"resource":"Im0","maxPixels":50}"#,
        &mut sink,
    )
    .expect_err("must reject image exceeding maxPixels");
    assert!(err.to_string().contains("pixel budget"));
    assert!(sink.is_empty());
}

#[test]
fn decodes_dct_jpeg_and_2bit_4bit_gray_and_1bit_smask_and_flate_chain() {
    // Encode a 4x2 DeviceRGB JPEG using dev-dep jpeg-encoder.
    let mut jpeg_buf = Vec::new();
    let encoder = jpeg_encoder::Encoder::new(&mut jpeg_buf, 100);
    let src_rgb: Vec<u8> = vec![
        240, 20, 20, 20, 240, 20, 20, 20, 240, 240, 240, 240, // row 0
        10, 10, 10, 128, 128, 128, 240, 240, 20, 20, 240, 240, // row 1
    ];
    encoder
        .encode(&src_rgb, 4, 2, jpeg_encoder::ColorType::Rgb)
        .expect("encode jpeg");

    // 1-bit SMask for 4x2: top row 1010 (0xA0), bottom row 0101 (0x50)
    let smask_bits = vec![0xA0u8, 0x50u8];

    // 2-bit DeviceGray 4x1: codes [0, 1, 2, 3] = 0b00_01_10_11 = 0x1B
    // Flate + ASCIIHex transport chain!
    let flated: [u8; 9] = [0x78, 0x9C, 0x93, 0x06, 0x00, 0x00, 0x1C, 0x00, 0x1C];
    let mut hex = String::new();
    for b in flated {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02X}");
    }
    hex.push('>');

    // 4-bit DeviceGray 2x1 inverted (/Decode [1 0]): codes [0, 15] = 0x0F -> [255, 0]
    let gray4_data = vec![0x0Fu8];

    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let smask_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 4,
            "Height" => 2,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 1,
        },
        smask_bits,
    ));
    let jpeg_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 4,
            "Height" => 2,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
            "SMask" => smask_id,
        },
        jpeg_buf,
    ));
    let gray2_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 4,
            "Height" => 1,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 2,
            "Filter" => vec![
                Object::Name(b"ASCIIHexDecode".to_vec()),
                Object::Name(b"FlateDecode".to_vec()),
            ],
        },
        hex.into_bytes(),
    ));
    let gray4_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 2,
            "Height" => 1,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 4,
            "Decode" => vec![1.into(), 0.into()],
        },
        gray4_data,
    ));
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"q 40 0 0 20 0 0 cm /Jpg0 Do Q q 40 0 0 10 50 0 cm /G2 Do Q q 20 0 0 10 100 0 cm /G4 Do Q"
            .to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        "Annots" => Vec::<Object>::new(), // Empty Annots [] must be admitted
        "Resources" => dictionary! {
            "XObject" => dictionary! {
                "Jpg0" => jpeg_id,
                "G2" => gray2_id,
                "G4" => gray4_id,
            },
        },
        "Contents" => content_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let cat_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat_id);
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).unwrap();

    let source = &pdf_bytes;
    let dl = read_list(source, 1).unwrap();
    let cmds: serde_json::Value = serde_json::from_slice(&dl).unwrap();
    assert_eq!(cmds.as_array().unwrap().len(), 3);

    // JPEG + 1-bit SMask
    let mut rgba_jpg = Vec::new();
    let rep = decode(
        source,
        br#"{"pageNumber":1,"resource":"Jpg0"}"#,
        &mut rgba_jpg,
    )
    .unwrap();
    assert!(matches!(
        rep,
        DecodePageImageReport::Decoded {
            width: 4,
            height: 2,
            byte_length: 32,
            has_alpha: true,
            is_mask: false,
            ..
        }
    ));
    let alphas: Vec<u8> = rgba_jpg.chunks_exact(4).map(|px| px[3]).collect();
    assert_eq!(alphas, vec![255, 0, 255, 0, 0, 255, 0, 255]);

    // 2-bit gray through ASCIIHex + Flate
    let mut rgba_g2 = Vec::new();
    let _ = decode(source, br#"{"pageNumber":1,"resource":"G2"}"#, &mut rgba_g2).unwrap();
    assert_eq!(
        rgba_g2,
        vec![0, 0, 0, 255, 85, 85, 85, 255, 170, 170, 170, 255, 255, 255, 255, 255]
    );

    // 4-bit inverted gray
    let mut rgba_g4 = Vec::new();
    let _ = decode(source, br#"{"pageNumber":1,"resource":"G4"}"#, &mut rgba_g4).unwrap();
    assert_eq!(rgba_g4, vec![255, 255, 255, 255, 0, 0, 0, 255]);
}

#[test]
fn file_request_runner_executes_op52_and_op53_with_page_binding() {
    use crate::{FileOperation, FileRequest, FileRequestIo, FileRequestRunner};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone)]
    struct MemHost {
        source: Rc<Vec<u8>>,
        sink: Rc<RefCell<Vec<u8>>>,
    }

    impl FileRequestIo for MemHost {
        fn source_len(&self, source: u32) -> std::io::Result<u64> {
            assert_eq!(source, 0);
            Ok(self.source.len() as u64)
        }
        fn source_read(&self, source: u32, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
            assert_eq!(source, 0);
            let start = offset as usize;
            let end = start + buffer.len();
            buffer.copy_from_slice(&self.source[start..end]);
            Ok(())
        }
        fn source_copy(&self, _: u32, _: u64, _: u64, _: u64) -> std::io::Result<bool> {
            Ok(false)
        }
        fn sink_write(&self, offset: u64, buffer: &[u8]) -> std::io::Result<()> {
            let mut sink = self.sink.borrow_mut();
            let start = offset as usize;
            let end = start + buffer.len();
            if sink.len() < end {
                sink.resize(end, 0);
            }
            sink[start..end].copy_from_slice(buffer);
            Ok(())
        }
        fn sink_read(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
            let sink = self.sink.borrow();
            let start = offset as usize;
            buffer.copy_from_slice(&sink[start..start + buffer.len()]);
            Ok(())
        }
    }

    // Two-page PDF: page 1 has /ImA, page 2 has /ImB. Page 2 must NOT resolve /ImA.
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let img_a = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 1, "Height" => 1,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
        },
        vec![12, 34, 56],
    ));
    let img_b = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 1, "Height" => 1,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        vec![200],
    ));
    let c1 = doc.add_object(Stream::new(
        dictionary! {},
        b"q 50 0 0 50 0 0 cm /ImA Do Q".to_vec(),
    ));
    let c2 = doc.add_object(Stream::new(
        dictionary! {},
        b"q 50 0 0 50 0 0 cm /ImB Do Q".to_vec(),
    ));
    let p1 = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "ImA" => img_a } },
        "Contents" => c1,
    });
    let p2 = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "ImB" => img_b } },
        "Contents" => c2,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![p1.into(), p2.into()],
            "Count" => 2,
        }),
    );
    let cat_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat_id);
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).unwrap();

    let host = MemHost {
        source: Rc::new(pdf_bytes),
        sink: Rc::new(RefCell::new(Vec::new())),
    };
    let runner = FileRequestRunner::new(host.clone());

    // Op 52: readPageDisplayList page 1
    let resp52 = runner
        .execute(FileRequest {
            operation: FileOperation::ReadPageDisplayList,
            source_count: 1,
            after_page: 0,
            pages: &[1],
            payload: &[],
        })
        .unwrap();
    let json52 = &resp52[crate::wasm_abi::BYTES_HEADER.bytes..];
    let dl1: serde_json::Value = serde_json::from_slice(json52).unwrap();
    assert_eq!(dl1[0]["op"], "image");
    assert_eq!(dl1[0]["resource"], "ImA");

    // Op 53: decode (page 1, ImA)
    let resp53_a = runner
        .execute(FileRequest {
            operation: FileOperation::DecodePageImageFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: br#"{"pageNumber":1,"resource":"ImA"}"#,
        })
        .unwrap();
    let rep_a: serde_json::Value =
        serde_json::from_slice(&resp53_a[crate::wasm_abi::WRITTEN_HEADER.bytes..]).unwrap();
    assert_eq!(rep_a["status"], "decoded");
    assert_eq!(rep_a["byteLength"], 4);
    assert_eq!(*host.sink.borrow(), vec![12, 34, 56, 255]);

    // Op 53: page 2 MUST NOT resolve page 1's ImA
    host.sink.borrow_mut().clear();
    let resp53_cross = runner
        .execute(FileRequest {
            operation: FileOperation::DecodePageImageFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: br#"{"pageNumber":2,"resource":"ImA"}"#,
        })
        .unwrap();
    let rep_cross: serde_json::Value =
        serde_json::from_slice(&resp53_cross[crate::wasm_abi::WRITTEN_HEADER.bytes..]).unwrap();
    assert_eq!(rep_cross["status"], "unsupported");
    assert!(host.sink.borrow().is_empty());

    // Op 53: decode (page 2, ImB)
    let resp53_b = runner
        .execute(FileRequest {
            operation: FileOperation::DecodePageImageFile,
            source_count: 1,
            after_page: 0,
            pages: &[],
            payload: br#"{"pageNumber":2,"resource":"ImB"}"#,
        })
        .unwrap();
    let rep_b: serde_json::Value =
        serde_json::from_slice(&resp53_b[crate::wasm_abi::WRITTEN_HEADER.bytes..]).unwrap();
    assert_eq!(rep_b["status"], "decoded");
    assert_eq!(*host.sink.borrow(), vec![200, 200, 200, 255]);
}
