use super::{decode_page_image, DecodePageImageReport};
use crate::scan_cleanup_pdf::SampleCompatibility;
use crate::types::Result;
use lopdf::{dictionary, Dictionary, Document, Object, Stream};
use std::io::Write;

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
    let (pdf, page) =
        crate::pdf_source::load_viewer_page_source(bytes, bytes.len() as u64, number)?;
    crate::viewer_resources::viewer_program(&pdf, page)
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

    // Unsupported ExtGState (SMask dict, AIS true, non-separable BM, unknown key) must decline.
    let pdf_smask_gs = make_single_page_pdf(
        b"/GS0 gs 0 0 10 10 re f",
        dictionary! {},
        Some(dictionary! {
            "ExtGState" => dictionary! {
                "GS0" => dictionary! {
                    "Type" => "ExtGState",
                    "SMask" => dictionary! { "Type" => "Mask", "S" => "Alpha" },
                },
            },
        }),
        None,
    );
    assert_eq!(read_list(&pdf_smask_gs, 1).unwrap(), b"null");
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
    let json52 = &resp52.data;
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
    let rep_a: serde_json::Value = serde_json::from_slice(&resp53_a.data).unwrap();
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
    let rep_cross: serde_json::Value = serde_json::from_slice(&resp53_cross.data).unwrap();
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
    let rep_b: serde_json::Value = serde_json::from_slice(&resp53_b.data).unwrap();
    assert_eq!(rep_b["status"], "decoded");
    assert_eq!(*host.sink.borrow(), vec![200, 200, 200, 255]);
}

#[test]
fn admits_ordinary_page_transparency_groups_including_indirect_and_declines_unsupported() {
    // Indirect page /Group with indirect /CS array [/DeviceRGB], /I true, /K false
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let cs_name_id = doc.add_object(Object::Name(b"DeviceRGB".to_vec()));
    let cs_arr_id = doc.add_object(Object::Array(vec![cs_name_id.into()]));
    let group_id = doc.add_object(dictionary! {
        "Type" => "Group",
        "S" => "Transparency",
        "CS" => cs_arr_id,
        "I" => true,
        "K" => false,
    });
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"1 0 0 rg 0 0 10 10 re f".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "Group" => group_id,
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
    let mut indirect_bytes = Vec::new();
    doc.save_to(&mut indirect_bytes).unwrap();
    let dl: serde_json::Value =
        serde_json::from_slice(&read_list(&indirect_bytes, 1).unwrap()).unwrap();
    assert_eq!(dl.as_array().unwrap().len(), 2);

    // Direct page /Group variants that must be admitted
    for group in [
        Object::Null,
        Object::Dictionary(dictionary! { "S" => "Transparency" }),
        Object::Dictionary(dictionary! { "S" => "Transparency", "CS" => "DeviceRGB" }),
        Object::Dictionary(dictionary! { "S" => "Transparency", "I" => false, "K" => false }),
        Object::Dictionary(
            dictionary! { "Type" => "Group", "S" => "Transparency", "CS" => Object::Null },
        ),
    ] {
        let pdf = make_single_page_pdf(
            b"0 0 10 10 re f",
            dictionary! {},
            None,
            Some(dictionary! { "Group" => group }),
        );
        let dl = read_list(&pdf, 1).unwrap();
        assert_ne!(
            dl, b"null",
            "ordinary page transparency group must be admitted"
        );
    }

    // Unsupported page /Group variants that must decline
    for (label, group) in [
        (
            "knockout page group",
            Object::Dictionary(
                dictionary! { "S" => "Transparency", "CS" => "DeviceRGB", "K" => true },
            ),
        ),
        (
            "DeviceGray group CS",
            Object::Dictionary(dictionary! { "S" => "Transparency", "CS" => "DeviceGray" }),
        ),
        (
            "DeviceCMYK group CS",
            Object::Dictionary(dictionary! { "S" => "Transparency", "CS" => "DeviceCMYK" }),
        ),
        (
            "ICCBased group CS",
            Object::Dictionary(dictionary! {
                "S" => "Transparency",
                "CS" => vec![Object::Name(b"ICCBased".to_vec()), Object::Null],
            }),
        ),
        (
            "missing /S subtype",
            Object::Dictionary(dictionary! { "Type" => "Group", "CS" => "DeviceRGB" }),
        ),
        (
            "non-Transparency subtype",
            Object::Dictionary(dictionary! { "S" => "CustomGroup" }),
        ),
        (
            "unknown key in Group",
            Object::Dictionary(dictionary! { "S" => "Transparency", "UnknownKey" => 1 }),
        ),
        (
            "non-dictionary Group",
            Object::Name(b"Transparency".to_vec()),
        ),
    ] {
        let pdf = make_single_page_pdf(
            b"0 0 10 10 re f",
            dictionary! {},
            None,
            Some(dictionary! { "Group" => group }),
        );
        assert_eq!(read_list(&pdf, 1).unwrap(), b"null", "must decline {label}");
    }
}

#[test]
fn supports_ext_g_state_alpha_blend_stroke_style_indirect_dash_nested_forms_images_and_save_restore(
) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();

    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1,
            "Height" => 1,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        vec![255, 0, 0],
    ));

    let dash_arr_id = doc.add_object(Object::Array(vec![Object::Integer(4), Object::Real(2.5)]));
    let dash_phase_id = doc.add_object(Object::Real(1.25));
    let dash_pair_id = doc.add_object(Object::Array(vec![
        dash_arr_id.into(),
        dash_phase_id.into(),
    ]));

    let gs_main = doc.add_object(dictionary! {
        "Type" => "ExtGState",
        "ca" => 0.4,
        "CA" => 0.8,
        "BM" => "Multiply",
        "LW" => 3.5,
        "LC" => 1,
        "LJ" => 2,
        "ML" => 6.0,
        "D" => dash_pair_id,
        "FL" => 2.0,
        "RI" => "Perceptual",
        "SMask" => "None",
        "TR" => "Identity",
        "TR2" => "Default",
        "BG2" => "Default",
        "UCR2" => "Default",
        "HT" => "Default",
        "OP" => false,
        "op" => false,
        "OPM" => 1,
        "AIS" => false,
        "SA" => true,
        "TK" => true,
        "SM" => 0.02,
    });
    let gs_form = doc.add_object(dictionary! {
        "Type" => "ExtGState",
        "ca" => 0.6,
        "BM" => vec![Object::Name(b"Screen".to_vec()), Object::Name(b"Normal".to_vec())],
    });
    let form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 50.into(), 50.into()],
            "Resources" => dictionary! {
                "ExtGState" => dictionary! { "GF" => gs_form },
                "XObject" => dictionary! { "Im0" => img_id },
            },
        },
        b"/GF gs 0 1 0 rg 0 0 20 20 re f 10 0 0 10 5 5 cm /Im0 Do".to_vec(),
    ));
    let content = b"1.5 i /Saturation ri q /GS1 gs 1 0 0 rg 0 0 1 RG 0 0 40 40 re B /Fm0 Do 5 5 10 10 re B Q 0 0 5 5 re B";
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceRGB" },
        "Resources" => dictionary! {
            "ExtGState" => dictionary! { "GS1" => gs_main },
            "XObject" => dictionary! { "Fm0" => form_id },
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

    let dl: serde_json::Value = serde_json::from_slice(&read_list(&pdf_bytes, 1).unwrap()).unwrap();
    let cmds = dl.as_array().expect("admitted display list");

    // First B uses ca=0.4, CA=0.8, BM=multiply, LW=3.5, LC=round, LJ=bevel, ML=6, D=[4,2.5]@1.25
    assert!(cmds.contains(&serde_json::json!({"op": "setFillAlpha", "alpha": 0.4})));
    assert!(cmds.contains(&serde_json::json!({"op": "setStrokeAlpha", "alpha": 0.8})));
    assert!(cmds.contains(&serde_json::json!({"op": "setBlendMode", "mode": "multiply"})));
    assert!(cmds.contains(&serde_json::json!({"op": "setLineWidth", "width": 3.5})));
    assert!(cmds.contains(&serde_json::json!({"op": "setLineCap", "cap": "round"})));
    assert!(cmds.contains(&serde_json::json!({"op": "setLineJoin", "join": "bevel"})));
    assert!(cmds.contains(&serde_json::json!({"op": "setMiterLimit", "limit": 6.0})));
    assert!(cmds
        .contains(&serde_json::json!({"op": "setLineDash", "array": [4.0, 2.5], "phase": 1.25})));

    // Nested form sets ca=0.6, BM=screen for its rect and image, then restores back to outer q frame
    assert!(cmds.contains(&serde_json::json!({"op": "setFillAlpha", "alpha": 0.6})));
    assert!(cmds.contains(&serde_json::json!({"op": "setBlendMode", "mode": "screen"})));

    // After outer Q, final B must resync fillAlpha=1, strokeAlpha=1, blendMode=source-over
    let last_paint_idx = cmds.iter().rposition(|c| c["op"] == "paint").unwrap();
    let tail = &cmds[..last_paint_idx];
    assert!(tail
        .iter()
        .rev()
        .any(|c| *c == serde_json::json!({"op": "setFillAlpha", "alpha": 1.0})));
    assert!(tail
        .iter()
        .rev()
        .any(|c| *c == serde_json::json!({"op": "setStrokeAlpha", "alpha": 1.0})));
    assert!(tail
        .iter()
        .rev()
        .any(|c| *c == serde_json::json!({"op": "setBlendMode", "mode": "source-over"})));
}

#[test]
fn syncs_fill_alpha_and_blend_mode_for_non_mask_images_and_text_glyphs() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 1,
            "Height" => 1,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        vec![10, 20, 30],
    ));
    let content = b"q /GS1 gs 20 0 0 20 0 0 cm /Im0 Do Q 20 0 0 20 30 0 cm /Im0 Do";
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "Resources" => dictionary! {
            "XObject" => dictionary! { "Im0" => img_id },
            "ExtGState" => dictionary! {
                "GS1" => dictionary! { "ca" => 0.5, "BM" => "Darken" },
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

    let dl: serde_json::Value = serde_json::from_slice(&read_list(&pdf_bytes, 1).unwrap()).unwrap();
    let cmds = dl.as_array().unwrap();
    assert_eq!(
        cmds[0],
        serde_json::json!({"op": "setFillAlpha", "alpha": 0.5})
    );
    assert_eq!(
        cmds[1],
        serde_json::json!({"op": "setBlendMode", "mode": "darken"})
    );
    assert_eq!(cmds[2]["op"], "image");
    assert_eq!(
        cmds[3],
        serde_json::json!({"op": "setFillAlpha", "alpha": 1.0})
    );
    assert_eq!(
        cmds[4],
        serde_json::json!({"op": "setBlendMode", "mode": "source-over"})
    );
    assert_eq!(cmds[5]["op"], "image");
}

#[test]
fn strictly_declines_unsupported_ext_g_state_entries() {
    let cases: Vec<(&str, Dictionary)> = vec![
        ("AIS true", dictionary! { "AIS" => true }),
        ("OP true", dictionary! { "OP" => true }),
        ("op true", dictionary! { "op" => true }),
        ("OPM 2", dictionary! { "OPM" => 2 }),
        ("non-separable Hue", dictionary! { "BM" => "Hue" }),
        (
            "non-separable Saturation",
            dictionary! { "BM" => "Saturation" },
        ),
        ("non-separable Color", dictionary! { "BM" => "Color" }),
        (
            "non-separable Luminosity",
            dictionary! { "BM" => "Luminosity" },
        ),
        (
            "BM array starting with non-separable",
            dictionary! { "BM" => vec![Object::Name(b"Luminosity".to_vec()), Object::Name(b"Normal".to_vec())] },
        ),
        (
            "empty BM array",
            dictionary! { "BM" => Vec::<Object>::new() },
        ),
        ("ca > 1", dictionary! { "ca" => 1.5 }),
        ("ca < 0", dictionary! { "ca" => -0.1 }),
        ("CA > 1", dictionary! { "CA" => 1.1 }),
        ("FL < 0", dictionary! { "FL" => -1.0 }),
        ("FL > 100", dictionary! { "FL" => 101.0 }),
        ("invalid RI", dictionary! { "RI" => "BogusIntent" }),
        ("negative LW", dictionary! { "LW" => -2.0 }),
        ("invalid LC", dictionary! { "LC" => 3 }),
        ("invalid LJ", dictionary! { "LJ" => -1 }),
        ("zero ML", dictionary! { "ML" => 0.0 }),
        (
            "all-zero D",
            dictionary! { "D" => vec![Object::Array(vec![0.into(), 0.into()]), 0.into()] },
        ),
        (
            "TR function",
            dictionary! { "TR" => dictionary! { "FunctionType" => 2 } },
        ),
        (
            "HT dictionary",
            dictionary! { "HT" => dictionary! { "HalftoneType" => 1 } },
        ),
        (
            "ExtGState Font",
            dictionary! { "Font" => vec![Object::Null, 12.into()] },
        ),
        (
            "unknown ExtGState key",
            dictionary! { "CustomVendorFlag" => true },
        ),
    ];

    for (label, gs_dict) in cases {
        let pdf = make_single_page_pdf(
            b"/GS0 gs 0 0 10 10 re f",
            dictionary! {},
            Some(dictionary! {
                "ExtGState" => dictionary! { "GS0" => gs_dict },
            }),
            None,
        );
        assert_eq!(read_list(&pdf, 1).unwrap(), b"null", "must decline {label}");
    }
}

#[test]
fn admits_all_twelve_separable_blend_modes_and_compatible() {
    let modes = [
        ("Normal", "source-over"),
        ("Compatible", "source-over"),
        ("Multiply", "multiply"),
        ("Screen", "screen"),
        ("Overlay", "overlay"),
        ("Darken", "darken"),
        ("Lighten", "lighten"),
        ("ColorDodge", "color-dodge"),
        ("ColorBurn", "color-burn"),
        ("HardLight", "hard-light"),
        ("SoftLight", "soft-light"),
        ("Difference", "difference"),
        ("Exclusion", "exclusion"),
    ];
    for (pdf_name, canvas_mode) in modes {
        let pdf = make_single_page_pdf(
            b"/GS0 gs 0 0 10 10 re f",
            dictionary! {},
            Some(dictionary! {
                "ExtGState" => dictionary! {
                    "GS0" => dictionary! { "BM" => pdf_name },
                },
            }),
            None,
        );
        let dl: serde_json::Value = serde_json::from_slice(&read_list(&pdf, 1).unwrap()).unwrap();
        let cmds = dl.as_array().expect("admitted blend mode");
        if canvas_mode == "source-over" {
            assert_eq!(
                cmds.len(),
                1,
                "{pdf_name} should stay default without setBlendMode"
            );
        } else {
            assert_eq!(
                cmds[0],
                serde_json::json!({"op": "setBlendMode", "mode": canvas_mode}),
                "wrong Canvas2D mode for {pdf_name}"
            );
        }
    }
}

#[test]
fn lut_1bit_stencil_and_gray_match_bit_by_bit_reference_with_tail_pixels() {
    // 13x3 non-byte-aligned 1-bit image (stride = 2 bytes/row, 5-bit tail)
    let w = 13usize;
    let h = 3usize;
    let data: Vec<u8> = vec![
        0b1011_0100,
        0b1101_0000, // row 0
        0b0000_0000,
        0b1111_1000, // row 1
        0b1111_1111,
        0b0101_1000, // row 2
    ];

    for (is_stencil, inverted) in [(true, false), (true, true), (false, false), (false, true)] {
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "BitsPerComponent" => 1,
        };
        if is_stencil {
            dict.set("ImageMask", true);
        } else {
            dict.set("ColorSpace", "DeviceGray");
        }
        if inverted {
            dict.set("Decode", vec![1.into(), 0.into()]);
        }

        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let img_id = doc.add_object(Stream::new(dict, data.clone()));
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

        let mut rgba = Vec::new();
        let report = decode(
            &pdf_bytes,
            br#"{"pageNumber":1,"resource":"Im0"}"#,
            &mut rgba,
        )
        .unwrap();
        assert!(matches!(
            report,
            DecodePageImageReport::Decoded {
                width: 13,
                height: 3,
                byte_length: 156,
                ..
            }
        ));

        let mut expected = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let row = &data[y * 2..(y + 1) * 2];
            for x in 0..w {
                let bit = (row[x / 8] & (0x80 >> (x % 8))) != 0;
                if is_stencil {
                    let alpha = if bit == inverted { 255 } else { 0 };
                    expected.extend_from_slice(&[255, 255, 255, alpha]);
                } else {
                    let g = if bit != inverted { 255 } else { 0 };
                    expected.extend_from_slice(&[g, g, g, 255]);
                }
            }
        }
        assert_eq!(
            rgba, expected,
            "1:1 LUT mismatch for is_stencil={is_stencil}, inverted={inverted}"
        );
    }
}

#[test]
fn downsamples_1bit_stencil_and_gray_with_uneven_ratios_preserving_thin_strokes() {
    // 2878x8 1-bit image downsampled to 1207x4 (real scan width ratio 2878 -> 1207).
    // White background (bit 1 for DeviceGray / bit 1 transparent for default Stencil),
    // with a 1-pixel vertical dark stroke at x = 1439 and a 1-pixel horizontal dark stroke at y = 2.
    let sw = 2878usize;
    let sh = 8usize;
    let ow = 1207u32;
    let oh = 4u32;
    let stride = sw.div_ceil(8);
    let mut data = vec![0xFFu8; stride * sh];
    // Horizontal dark stroke on row y = 2 (all 0 bits)
    for b in &mut data[2 * stride..3 * stride] {
        *b = 0x00;
    }
    // Vertical 1-px dark stroke at x = 1439 across all rows
    for y in 0..sh {
        data[y * stride + (1439 / 8)] &= !(0x80 >> (1439 % 8));
    }

    // Build floating-point exact area reference for 1-bit value in {0.0, 255.0}.
    let bit_at =
        |x: usize, y: usize| -> bool { (data[y * stride + (x / 8)] & (0x80 >> (x % 8))) != 0 };

    for (is_stencil, inverted) in [(true, false), (true, true), (false, false), (false, true)] {
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => sw as i64,
            "Height" => sh as i64,
            "BitsPerComponent" => 1,
        };
        if is_stencil {
            dict.set("ImageMask", true);
        } else {
            dict.set("ColorSpace", "DeviceGray");
        }
        if inverted {
            dict.set("Decode", vec![1.into(), 0.into()]);
        }

        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let img_id = doc.add_object(Stream::new(dict, data.clone()));
        let content_id = doc.add_object(Stream::new(dictionary! {}, b"/Im0 Do".to_vec()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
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

        let req = serde_json::to_vec(&serde_json::json!({
            "pageNumber": 1,
            "resource": "Im0",
            "targetWidth": ow,
            "targetHeight": oh,
        }))
        .unwrap();
        let mut rgba = Vec::new();
        let report = decode(&pdf_bytes, &req, &mut rgba).unwrap();
        assert_eq!(
            report,
            DecodePageImageReport::Decoded {
                format: "rgba8",
                width: ow,
                height: oh,
                byte_length: u64::from(ow) * u64::from(oh) * 4,
                is_mask: is_stencil,
                has_alpha: is_stencil,
                interpolate: false,
                compatibility: SampleCompatibility::Exact,
            }
        );
        assert_eq!(rgba.len(), (ow as usize) * (oh as usize) * 4);

        // Verify uniform background pixel (ox=10, oy=0) has zero banding.
        let bg_px = &rgba[10 * 4..10 * 4 + 4];
        if is_stencil {
            let expected_a = if inverted { 255 } else { 0 };
            assert_eq!(bg_px, &[255, 255, 255, expected_a]);
        } else {
            let expected_g = if inverted { 0 } else { 255 };
            assert_eq!(bg_px, &[expected_g, expected_g, expected_g, 255]);
        }

        // Verify horizontal stroke (row oy=1 covers source rows y=2..4, so 50% dark -> 128).
        let h_stroke_px = &rgba[((ow as usize) + 10) * 4..((ow as usize) + 10) * 4 + 4];
        if is_stencil {
            assert_eq!(h_stroke_px[0..3], [255, 255, 255]);
            assert!((h_stroke_px[3] as i32 - 128).abs() <= 1);
        } else {
            assert_eq!(h_stroke_px[3], 255);
            assert!((h_stroke_px[0] as i32 - 128).abs() <= 1);
        }

        // Verify vertical 1-px stroke at sx=1439 is preserved at ox = floor(1439 * 1207 / 2878) = 603.
        let stroke_ox = (1439 * ow as usize) / sw;
        let v_stroke_px = &rgba[stroke_ox * 4..stroke_ox * 4 + 4];
        if is_stencil {
            let bg_a = if inverted { 255 } else { 0 };
            assert_ne!(
                v_stroke_px[3], bg_a,
                "1-px vertical stroke must be preserved in stencil alpha"
            );
        } else {
            let bg_g = if inverted { 0 } else { 255 };
            assert_ne!(
                v_stroke_px[0], bg_g,
                "1-px vertical stroke must be preserved in DeviceGray"
            );
        }

        // Spot-check exact area coverage against floating-point reference across sample columns.
        for oy in 0..oh as usize {
            let y0 = (oy * sh) as f64 / oh as f64;
            let y1 = ((oy + 1) * sh) as f64 / oh as f64;
            for ox in [0usize, 1, 602, 603, 604, 1205, 1206] {
                let x0 = (ox * sw) as f64 / ow as f64;
                let x1 = ((ox + 1) * sw) as f64 / ow as f64;
                let mut sum = 0.0f64;
                let mut area = 0.0f64;
                for sy in (y0.floor() as usize)..(y1.ceil() as usize).min(sh) {
                    let wy = ((sy + 1) as f64).min(y1) - (sy as f64).max(y0);
                    for sx in (x0.floor() as usize)..(x1.ceil() as usize).min(sw) {
                        let wx = ((sx + 1) as f64).min(x1) - (sx as f64).max(x0);
                        let bit = bit_at(sx, sy);
                        let v = if is_stencil {
                            if bit == inverted {
                                255.0
                            } else {
                                0.0
                            }
                        } else if bit != inverted {
                            255.0
                        } else {
                            0.0
                        };
                        sum += v * wx * wy;
                        area += wx * wy;
                    }
                }
                let expected_v = (sum / area).round() as u8;
                let idx = (oy * ow as usize + ox) * 4;
                let actual_v = if is_stencil { rgba[idx + 3] } else { rgba[idx] };
                assert!(
                    (actual_v as i32 - expected_v as i32).abs() <= 1,
                    "area mismatch at ({ox},{oy}) is_stencil={is_stencil} inv={inverted}: got {actual_v}, expected {expected_v}"
                );
            }
        }
    }
}

#[test]
fn downsamples_8bit_gray_rgb_indexed_and_soft_mask() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();

    // 4x2 8-bit DeviceGray -> 2x1:
    // row 0: [0, 100, 200, 250]
    // row 1: [20, 80, 180, 230]
    // left 2x2 avg = (0+100+20+80)/4 = 50; right 2x2 avg = (200+250+180+230)/4 = 215
    let gray8_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 4, "Height" => 2,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        vec![0, 100, 200, 250, 20, 80, 180, 230],
    ));

    // 4x2 8-bit DeviceRGB + 8-bit SMask -> 2x1
    let smask8_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 4, "Height" => 2,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        vec![0, 40, 200, 240, 40, 80, 200, 240],
    ));
    let rgb_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 4, "Height" => 2,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            "SMask" => smask8_id,
        },
        vec![
            // row 0: (10,20,30), (30,40,50), (100,110,120), (140,150,160)
            10, 20, 30, 30, 40, 50, 100, 110, 120, 140, 150, 160,
            // row 1: (50,60,70), (70,80,90), (180,190,200), (220,230,240)
            50, 60, 70, 70, 80, 90, 180, 190, 200, 220, 230, 240,
        ],
    ));

    // 4x2 Indexed over DeviceRGB + 1-bit SMask -> 2x1
    // palette: 0 -> (0, 100, 200), 1 -> (200, 100, 0)
    let smask1_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 4, "Height" => 2,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 1,
        },
        vec![0b1100_0000, 0b1010_0000], // left 2x2 has 3 ones -> 191, right 2x2 has 1 one -> 64
    ));
    let indexed_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 4, "Height" => 2,
            "ColorSpace" => vec![
                Object::Name(b"Indexed".to_vec()),
                Object::Name(b"DeviceRGB".to_vec()),
                Object::Integer(1),
                Object::String(vec![0, 100, 200, 200, 100, 0], lopdf::StringFormat::Literal),
            ],
            "BitsPerComponent" => 8,
            "SMask" => smask1_id,
        },
        vec![0, 1, 1, 1, 0, 1, 1, 1], // left: 2x(0)+2x(1) -> (100,100,100); right: 4x(1) -> (200,100,0)
    ));

    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"/G8 Do /Rgb0 Do /Idx0 Do".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "Resources" => dictionary! {
            "XObject" => dictionary! {
                "G8" => gray8_id,
                "Rgb0" => rgb_id,
                "Idx0" => indexed_id,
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

    // 8-bit Gray
    let mut out = Vec::new();
    let rep = decode(
        &pdf_bytes,
        br#"{"pageNumber":1,"resource":"G8","targetWidth":2,"targetHeight":1}"#,
        &mut out,
    )
    .unwrap();
    assert!(matches!(
        rep,
        DecodePageImageReport::Decoded {
            width: 2,
            height: 1,
            byte_length: 8,
            ..
        }
    ));
    assert_eq!(out, vec![50, 50, 50, 255, 215, 215, 215, 255]);

    // 8-bit RGB + 8-bit SMask
    out.clear();
    let rep = decode(
        &pdf_bytes,
        br#"{"pageNumber":1,"resource":"Rgb0","targetWidth":2,"targetHeight":1}"#,
        &mut out,
    )
    .unwrap();
    assert!(matches!(
        rep,
        DecodePageImageReport::Decoded {
            width: 2,
            height: 1,
            byte_length: 8,
            has_alpha: true,
            ..
        }
    ));
    assert_eq!(out, vec![55, 65, 75, 40, 162, 172, 182, 220]);

    // Indexed + 1-bit SMask
    out.clear();
    let rep = decode(
        &pdf_bytes,
        br#"{"pageNumber":1,"resource":"Idx0","targetWidth":2,"targetHeight":1}"#,
        &mut out,
    )
    .unwrap();
    assert!(matches!(
        rep,
        DecodePageImageReport::Decoded {
            width: 2,
            height: 1,
            byte_length: 8,
            has_alpha: true,
            ..
        }
    ));
    assert_eq!(out, vec![67, 100, 133, 191, 200, 100, 0, 64]);
}

#[test]
fn downsamples_soft_masked_images_without_leaking_transparent_rgb() {
    let make_alternating_pdf = |hidden_rgb: [u8; 3], with_smask: bool| {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let (w, h) = (64usize, 32usize);
        let mut rgb = Vec::with_capacity(w * h * 3);
        let mut mask = Vec::with_capacity(w * h);
        for _y in 0..h {
            for x in 0..w {
                let is_hidden = (x & 1) == 0;
                rgb.extend_from_slice(if is_hidden { &hidden_rgb } else { &[0, 0, 255] });
                mask.push(if is_hidden { 0 } else { 255 });
            }
        }
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        };
        if with_smask {
            let smask_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => w as i64,
                    "Height" => h as i64,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                mask,
            ));
            dict.set("SMask", smask_id);
        }
        let img_id = doc.add_object(Stream::new(dict, rgb));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 32 0 0 16 0 0 cm /Im0 Do Q".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 32.into(), 16.into()],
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
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    };

    let req =
        br#"{"pageNumber":1,"resource":"Im0","maxPixels":2048,"targetWidth":32,"targetHeight":16}"#;

    let red_pdf = make_alternating_pdf([255, 0, 0], true);
    let mut red_out = Vec::new();
    let red_rep = decode(&red_pdf, req, &mut red_out).unwrap();
    assert!(matches!(
        red_rep,
        DecodePageImageReport::Decoded {
            width: 32,
            height: 16,
            byte_length: 2048,
            has_alpha: true,
            ..
        }
    ));

    let green_pdf = make_alternating_pdf([0, 255, 0], true);
    let mut green_out = Vec::new();
    decode(&green_pdf, req, &mut green_out).unwrap();

    assert_eq!(red_out, green_out);
    assert!(red_out.chunks_exact(4).all(|px| px == [0, 0, 255, 128]));

    // Opaque control unchanged
    let opaque_pdf = make_alternating_pdf([255, 0, 0], false);
    let mut opaque_out = Vec::new();
    decode(&opaque_pdf, req, &mut opaque_out).unwrap();
    assert!(opaque_out
        .chunks_exact(4)
        .all(|px| px == [128, 0, 128, 255]));

    // DeviceGray 8-bit + inverted 8-bit SMask and all-zero alpha block
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let smask_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 4, "Height" => 1,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            "Decode" => vec![1.into(), 0.into()], // inverted: [255, 0, 255, 255] -> alpha [0, 255, 0, 0]
        },
        vec![255, 0, 255, 255],
    ));
    let gray_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 4, "Height" => 1,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            "SMask" => smask_id,
        },
        vec![255, 42, 200, 180], // left 2: hidden 255, visible 42; right 2: all hidden
    ));
    let content_id = doc.add_object(Stream::new(dictionary! {}, b"/G0 Do".to_vec()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 4.into(), 1.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "G0" => gray_id } },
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
    let mut gray_pdf = Vec::new();
    doc.save_to(&mut gray_pdf).unwrap();

    let mut gray_out = Vec::new();
    decode(
        &gray_pdf,
        br#"{"pageNumber":1,"resource":"G0","targetWidth":2,"targetHeight":1}"#,
        &mut gray_out,
    )
    .unwrap();
    assert_eq!(gray_out, vec![42, 42, 42, 128, 0, 0, 0, 0]);
}

#[test]
fn validates_target_dimensions_and_never_upscales() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => 6, "Height" => 4,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        vec![120; 24],
    ));
    let content_id = doc.add_object(Stream::new(dictionary! {}, b"/Im0 Do".to_vec()));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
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

    // Invalid requests: only one axis, zero, exceeding max dimension, exceeding maxPixels
    for bad_req in [
        r#"{"pageNumber":1,"resource":"Im0","targetWidth":3}"#,
        r#"{"pageNumber":1,"resource":"Im0","targetHeight":2}"#,
        r#"{"pageNumber":1,"resource":"Im0","targetWidth":0,"targetHeight":2}"#,
        r#"{"pageNumber":1,"resource":"Im0","targetWidth":3,"targetHeight":0}"#,
        r#"{"pageNumber":1,"resource":"Im0","targetWidth":32769,"targetHeight":2}"#,
        r#"{"pageNumber":1,"resource":"Im0","maxPixels":24,"targetWidth":5,"targetHeight":5}"#,
    ] {
        let mut sink = Vec::new();
        assert!(
            decode(&pdf_bytes, bad_req.as_bytes(), &mut sink).is_err(),
            "must reject {bad_req}"
        );
        assert!(sink.is_empty());
    }

    // Target >= native on both axes -> returns native (6, 4) without upscaling
    let mut sink = Vec::new();
    let rep = decode(
        &pdf_bytes,
        br#"{"pageNumber":1,"resource":"Im0","targetWidth":12,"targetHeight":8}"#,
        &mut sink,
    )
    .unwrap();
    assert!(matches!(
        rep,
        DecodePageImageReport::Decoded {
            width: 6,
            height: 4,
            byte_length: 96,
            ..
        }
    ));

    // Target smaller on one axis, larger on the other -> clamps to (3, 4)
    sink.clear();
    let rep = decode(
        &pdf_bytes,
        br#"{"pageNumber":1,"resource":"Im0","targetWidth":3,"targetHeight":10}"#,
        &mut sink,
    )
    .unwrap();
    assert!(matches!(
        rep,
        DecodePageImageReport::Decoded {
            width: 3,
            height: 4,
            byte_length: 48,
            ..
        }
    ));
    assert_eq!(sink.len(), 48);
    assert!(sink.chunks_exact(4).all(|px| px == [120, 120, 120, 255]));
}

#[test]
fn fast_skips_invisible_ocr_text_while_preserving_graphics_state_and_visible_text() {
    // 1. Invisible OCR block with an unsupported font subtype (Type3) + second BT inheriting 3 Tr,
    //    followed by a visible BT switching to 0 Tr and using Standard14 Helvetica (/F1).
    let pdf = make_single_page_pdf(
        b"BT 3 Tr /FBad 12 Tf 1 0 0 1 10 20 Tm (OCR word) Tj [(a) -20 (b)] TJ ET \
          BT (more OCR inheriting 3 Tr) Tj ET \
          BT /F1 12 Tf 0 Tr 1 0 0 1 10 40 Tm (Hi) Tj ET",
        dictionary! {},
        Some(dictionary! {
            "Font" => dictionary! {
                "FBad" => dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type3",
                },
                "F1" => dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "Helvetica",
                },
            },
        }),
        None,
    );
    let dl: serde_json::Value = serde_json::from_slice(&read_list(&pdf, 1).unwrap()).unwrap();
    let cmds = dl.as_array().expect("admitted display list");
    let draw_glyphs: Vec<_> = cmds.iter().filter(|c| c["op"] == "drawGlyph").collect();
    assert_eq!(draw_glyphs.len(), 2, "only visible 'H' and 'i' should draw");

    // 2. Font selected in an invisible BT persists into a subsequent visible BT (lazy resolution).
    let pdf_persist = make_single_page_pdf(
        b"BT 3 Tr /F1 12 Tf (hidden) Tj ET BT 0 Tr 1 0 0 1 5 5 Tm (A) Tj ET",
        dictionary! {},
        Some(dictionary! {
            "Font" => dictionary! {
                "F1" => dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "Helvetica",
                },
            },
        }),
        None,
    );
    let dl_persist: serde_json::Value =
        serde_json::from_slice(&read_list(&pdf_persist, 1).unwrap()).unwrap();
    let glyphs_persist: Vec<_> = dl_persist
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["op"] == "drawGlyph")
        .collect();
    assert_eq!(glyphs_persist.len(), 1);

    // 3. Mixed 3 Tr + 0 Tr inside a single BT must NOT fast-skip: visible text advances past hidden prefix.
    let pdf_mixed = make_single_page_pdf(
        b"BT /F1 10 Tf 1 0 0 1 0 0 Tm 3 Tr (A) Tj 0 Tr (A) Tj ET",
        dictionary! {},
        Some(dictionary! {
            "Font" => dictionary! {
                "F1" => dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => "Helvetica",
                },
            },
        }),
        None,
    );
    let dl_mixed: serde_json::Value =
        serde_json::from_slice(&read_list(&pdf_mixed, 1).unwrap()).unwrap();
    let glyphs_mixed: Vec<_> = dl_mixed
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["op"] == "drawGlyph")
        .collect();
    assert_eq!(glyphs_mixed.len(), 1);
    let tx = glyphs_mixed[0]["matrix"][4].as_f64().unwrap();
    assert!(
        tx > 5.0,
        "visible glyph after invisible prefix in same BT must advance X (got {tx})"
    );
}

#[test]
fn declines_an_oversized_display_list_so_the_tile_renderer_can_take_over() {
    let mut content = b"0 0 1 rg 0 0 100 100 re f\n".to_vec();
    content.resize(crate::viewer_resources::MAX_CONTENT_BYTES + 1, b' ');
    let pdf = make_single_page_pdf(&content, dictionary! {}, None, None);
    assert_eq!(read_list(&pdf, 1).unwrap(), b"null");
}
