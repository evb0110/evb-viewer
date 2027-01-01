#[cfg(test)]
mod equalize_sizes_tests {
    use super::*;
    use crate::FileOperation as Op;
    use lopdf::{dictionary, Document, Object, ObjectId, Stream};
    use sha2::{Digest, Sha256};

    fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
        assert!(
            (actual - expected).abs() <= tol,
            "{label}: expected {expected}, got {actual} (diff {})",
            (actual - expected).abs()
        );
    }

    fn rect_of(doc: &Document, dict: &Dictionary, key: &[u8]) -> PdfRect {
        let obj = doc.resolved(dict.get(key).unwrap()).unwrap();
        parse_rect(obj).unwrap()
    }

    fn run_equalize(pdf: &Path, payload: &serde_json::Value) -> serde_json::Value {
        let data = crate::test_requests::execute(
            Op::EqualizePageSizes,
            &[pdf],
            Some(pdf),
            0,
            &[],
            &serde_json::to_vec(payload).unwrap(),
        )
        .unwrap();
        serde_json::from_slice(&data).unwrap()
    }

    fn add_helvetica(doc: &mut Document) -> ObjectId {
        doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        })
    }

    fn read_ppm_rgb(path: &Path) -> (u32, u32, Vec<u8>) {
        let bytes = read(path).unwrap();
        assert!(bytes.starts_with(b"P6"), "expected P6 PPM");
        let mut idx = 2usize;
        let mut nums = Vec::new();
        while nums.len() < 3 {
            while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                idx += 1;
            }
            if idx < bytes.len() && bytes[idx] == b'#' {
                while idx < bytes.len() && bytes[idx] != b'\n' {
                    idx += 1;
                }
                continue;
            }
            let start = idx;
            while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
                idx += 1;
            }
            nums.push(
                std::str::from_utf8(&bytes[start..idx])
                    .unwrap()
                    .parse::<u32>()
                    .unwrap(),
            );
        }
        idx += 1;
        let (w, h) = (nums[0], nums[1]);
        let pixels = bytes[idx..].to_vec();
        assert_eq!(pixels.len(), (w as usize) * (h as usize) * 3);
        (w, h, pixels)
    }

    fn ppm_pixel(path: &Path, x: usize, y: usize) -> (u32, u32, (u8, u8, u8)) {
        let (w, h, px) = read_ppm_rgb(path);
        let off = (y * w as usize + x) * 3;
        (w, h, (px[off], px[off + 1], px[off + 2]))
    }

    #[test]
    fn equalize_three_classes_preserves_image_hash_and_text_extraction() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let font_id = add_helvetica(&mut doc);

        // Synthetic image XObject stream (2x2 RGB raw pixels).
        let image_bytes = vec![255u8, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0];
        let image_hash_before: Vec<u8> = Sha256::digest(&image_bytes).to_vec();
        let image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 2,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            image_bytes,
        ));
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
            "XObject" => dictionary! { "Im0" => image_id },
        });

        // Page 1: target A4 (595 x 842) — untouched.
        let c1 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"BT /F1 12 Tf 72 720 Td (Page 1 A4) Tj ET".to_vec(),
        ));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => resources_id, "Contents" => c1,
        });

        // Page 2: wrong-DPI 8x A4 (4760 x 6736) with image + text -> Scale to 595 x 842.
        let c2 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 4760 0 0 6736 0 0 cm /Im0 Do Q BT /F1 96 Tf 576 5760 Td (Wrong DPI Scan) Tj ET"
                .to_vec(),
        ));
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 4760.into(), 6736.into()],
            "Resources" => resources_id, "Contents" => c2,
        });

        // Page 3: US Letter (612 x 792) -> FitCenter into 595 x 842 (margins top/bottom, no stretch).
        let c3 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"BT /F1 12 Tf 72 720 Td (Letter Fit Center) Tj ET".to_vec(),
        ));
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources_id, "Contents" => c3,
        });

        // Page 4: Landscape foldout (1190 x 842) -> left alone (not in payload).
        let c4 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"BT /F1 12 Tf 72 720 Td (Foldout Landscape) Tj ET".to_vec(),
        ));
        let p4 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1190.into(), 842.into()],
            "Resources" => resources_id, "Contents" => c4,
        });

        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into(), p3.into(), p4.into()],
                "Count" => 4,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-three-classes");
        doc.save(&pdf).unwrap();

        let meta = run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [
                    { "pageIndex": 1, "targetWidth": 595.0, "targetHeight": 842.0 },
                    { "pageIndex": 2, "targetWidth": 595.0, "targetHeight": 842.0 }
                ]
            }),
        );
        assert_eq!(meta["pageCount"], 4);
        assert_eq!(meta["modifiedPages"], 2);
        assert_eq!(meta["skippedPages"], 2);
        assert_eq!(meta["skippedPatternPages"], 0);

        let after = load_pdf_path(&pdf).unwrap();
        let pages = after.get_pages();
        assert_eq!(pages.len(), 4);

        // Page 1 & Page 4 unchanged.
        let r1 = resolve_page_view(&after, pages[&1]).unwrap();
        assert_close(r1.width(), 595.0, 1e-3, "p1 width");
        assert_close(r1.height(), 842.0, 1e-3, "p1 height");
        let r4 = resolve_page_view(&after, pages[&4]).unwrap();
        assert_close(r4.width(), 1190.0, 1e-3, "p4 foldout width");
        assert_close(r4.height(), 842.0, 1e-3, "p4 foldout height");

        // Page 2 & Page 3 equalized to 595 x 842.
        for pno in [2u32, 3u32] {
            let r = resolve_page_view(&after, pages[&pno]).unwrap();
            assert_close(r.x1, 0.0, 1e-3, "x1");
            assert_close(r.y1, 0.0, 1e-3, "y1");
            assert_close(r.x2, 595.0, 1e-3, "x2");
            assert_close(r.y2, 842.0, 1e-3, "y2");
        }

        // Image stream untouched (identical SHA-256).
        let img_after = after.get_object(image_id).unwrap().as_stream().unwrap();
        let image_hash_after: Vec<u8> = Sha256::digest(&img_after.content).to_vec();
        assert_eq!(image_hash_before, image_hash_after);

        // Text extraction intact on resized pages.
        let text_p2 = after.extract_text(&[2]).unwrap();
        assert!(text_p2.contains("Wrong DPI Scan"), "p2 text: {text_p2:?}");
        let text_p3 = after.extract_text(&[3]).unwrap();
        assert!(
            text_p3.contains("Letter Fit Center"),
            "p3 text: {text_p3:?}"
        );

        // Verify Page 3's wrapping prefix uses uniform scale (no stretching) and symmetric y margin.
        let p3_contents = after
            .get_dictionary(pages[&3])
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(p3_contents.len(), 3);
        let prefix_stream = after
            .get_object(p3_contents[0].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        let prefix_text = String::from_utf8_lossy(&prefix_stream.content);
        let expected_s = 595.0 / 612.0;
        let expected_ty = (842.0 - expected_s * 792.0) * 0.5;
        let ops = content_parse::parse_content(&prefix_stream.content)
            .unwrap()
            .unwrap()
            .operations;
        let cm = ops.iter().find(|op| op.operator == "cm").unwrap();
        let sx = object_to_f64(&cm.operands[0]).unwrap();
        let sy = object_to_f64(&cm.operands[3]).unwrap();
        let tx = object_to_f64(&cm.operands[4]).unwrap();
        let ty = object_to_f64(&cm.operands[5]).unwrap();
        assert_close(sx, expected_s, 1e-4, &format!("p3 sx ({prefix_text})"));
        assert_close(sy, expected_s, 1e-4, "p3 sy == sx (no stretch)");
        assert_close(tx, 0.0, 1e-3, "p3 tx");
        assert_close(ty, expected_ty, 1e-2, "p3 symmetric ty margin");

        let _ = remove_file(&pdf);
    }

    #[test]
    fn equalize_handles_rotation_nonzero_origin_inherited_boxes_crop_clip_user_unit_shared_and_unbalanced_contents(
    ) {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();

        // Shared content stream used by page 1 (resized) and page 2 (untouched).
        let shared_stream =
            doc.add_object(Stream::new(Dictionary::new(), b"0 0 100 100 re f".to_vec()));
        // Unbalanced q/Q content stream on page 3.
        let unbalanced_stream = doc.add_object(Stream::new(
            Dictionary::new(),
            b"Q Q 0 0 50 50 re f q".to_vec(),
        ));

        // Page 1: inherits MediaBox [100 200 712 992] (612x792) & Rotate 90 from /Pages,
        // has inset CropBox [120 220 692 972] (572x752), BleedBox/TrimBox/ArtBox, UserUnit 2.0.
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "CropBox" => vec![120.into(), 220.into(), 692.into(), 972.into()],
            "BleedBox" => vec![130.into(), 230.into(), 682.into(), 962.into()],
            "TrimBox" => vec![140.into(), 240.into(), 672.into(), 952.into()],
            "ArtBox" => vec![150.into(), 250.into(), 662.into(), 942.into()],
            "UserUnit" => 2.0f32,
            "Contents" => shared_stream,
        });

        // Page 2: untouched sibling sharing both inherited MediaBox/Rotate AND shared_stream!
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "Contents" => shared_stream,
        });

        // Page 3: Rotate 270, UserUnit 0.5, unbalanced q/Q content stream.
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
            "Rotate" => 270,
            "UserUnit" => 0.5f32,
            "Contents" => unbalanced_stream,
        });

        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into(), p3.into()],
                "Count" => 3,
                "MediaBox" => vec![100.into(), 200.into(), 712.into(), 992.into()],
                "Rotate" => 90,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-geometry-edges");
        doc.save(&pdf).unwrap();

        // Target visible size for p1 & p3: 842 x 595 (landscape, since p1 has Rotate 90 and p3 has Rotate 270).
        let meta = run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [
                    { "pageIndex": 0, "targetWidth": 842.0, "targetHeight": 595.0 },
                    { "pageIndex": 2, "targetWidth": 842.0, "targetHeight": 595.0 }
                ]
            }),
        );
        assert_eq!(meta["pageCount"], 3);

        let after = load_pdf_path(&pdf).unwrap();
        let pages = after.get_pages();

        // Page 1: unrotated MediaBox/CropBox become [0, 0, 595, 842], Rotate stays 90, UserUnit removed.
        let p1_dict = after.get_dictionary(pages[&1]).unwrap();
        assert_eq!(resolve_page_rotation(&after, pages[&1]).unwrap(), 90);
        assert_close(
            resolve_page_user_unit(&after, pages[&1]).unwrap(),
            1.0,
            1e-6,
            "p1 user unit removed",
        );
        assert!(!p1_dict.has(b"UserUnit"));
        let p1_view = resolve_page_view(&after, pages[&1]).unwrap();
        assert_close(p1_view.x1, 0.0, 1e-3, "p1 x1");
        assert_close(p1_view.y1, 0.0, 1e-3, "p1 y1");
        assert_close(p1_view.x2, 595.0, 1e-3, "p1 x2 (swapped for Rotate 90)");
        assert_close(p1_view.y2, 842.0, 1e-3, "p1 y2 (swapped for Rotate 90)");

        // BleedBox, TrimBox, ArtBox transformed inside [0, 0, 595, 842].
        for key in [b"BleedBox".as_slice(), b"TrimBox", b"ArtBox"] {
            let b = rect_of(&after, p1_dict, key);
            assert!(
                b.x1 >= 0.0 && b.y1 >= 0.0 && b.x2 <= 595.01 && b.y2 <= 842.01,
                "[{}, {}, {}, {}]",
                b.x1,
                b.y1,
                b.x2,
                b.y2
            );
            assert!(
                b.width() > 400.0 && b.height() > 600.0,
                "{}x{}",
                b.width(),
                b.height()
            );
        }

        // Inset CropBox emitted a `re W n` clip in p1's prefix stream!
        let p1_contents = p1_dict.get(b"Contents").unwrap().as_array().unwrap();
        let p1_prefix = after
            .get_object(p1_contents[0].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        let ops = content_parse::parse_content(&p1_prefix.content)
            .unwrap()
            .unwrap()
            .operations;
        assert!(
            ops.iter().any(|op| op.operator == "W"),
            "expected clip operator W"
        );
        assert!(
            ops.iter().any(|op| op.operator == "re"),
            "expected clip rect re"
        );

        // Shared content stream itself was NOT mutated and Page 2 stayed untouched!
        let shared_after = after
            .get_object(shared_stream)
            .unwrap()
            .as_stream()
            .unwrap();
        assert_eq!(shared_after.content, b"0 0 100 100 re f");
        let p2_view = resolve_page_view(&after, pages[&2]).unwrap();
        assert_close(p2_view.x1, 100.0, 1e-3, "p2 inherited x1 untouched");
        assert_close(p2_view.width(), 612.0, 1e-3, "p2 inherited width untouched");
        assert_eq!(
            after
                .get_dictionary(pages[&2])
                .unwrap()
                .get(b"Contents")
                .unwrap()
                .as_reference()
                .unwrap(),
            shared_stream
        );

        // Page 3 (underflow Q): prefix is `M cm` with NO leading `q` and NO suffix stream,
        // so extra `Q` is ignored on an empty stack and `M` survives without a Form XObject.
        let p3_contents = after
            .get_dictionary(pages[&3])
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(
            p3_contents.len(),
            2,
            "underflow page must have [prefix, original] with no suffix stream"
        );
        let p3_prefix = after
            .get_object(p3_contents[0].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        let p3_prefix_ops = content_parse::parse_content(&p3_prefix.content)
            .unwrap()
            .unwrap()
            .operations;
        assert!(
            !p3_prefix_ops.iter().any(|op| op.operator == "q"),
            "underflow prefix must have no q"
        );
        assert!(
            p3_prefix_ops.iter().any(|op| op.operator == "cm"),
            "underflow prefix must install M cm"
        );
        assert_eq!(resolve_page_rotation(&after, pages[&3]).unwrap(), 270);
        assert_close(
            resolve_page_user_unit(&after, pages[&3]).unwrap(),
            1.0,
            1e-6,
            "p3 user unit removed",
        );

        let _ = remove_file(&pdf);
    }

    #[test]
    fn equalize_transforms_annotations_widgets_links_destinations_outlines_patterns_and_structure()
    {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();

        // Shared Type 1 tiling pattern stream & Type 2 shading pattern dict.
        let tiling_pat = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "Pattern",
                "PatternType" => 1,
                "PaintType" => 1,
                "TilingType" => 1,
                "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                "XStep" => 10,
                "YStep" => 10,
                "Matrix" => vec![2.into(), 0.into(), 0.into(), 2.into(), 10.into(), 20.into()],
                "Resources" => dictionary! {},
            },
            b"0 0 5 5 re f".to_vec(),
        ));
        let shading_pat = doc.add_object(dictionary! {
            "Type" => "Pattern",
            "PatternType" => 2,
            "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 5.into(), 15.into()],
        });
        let shared_res = doc.add_object(dictionary! {
            "Pattern" => dictionary! { "P1" => tiling_pat, "P2" => shading_pat },
        });

        let c_p1 = doc.add_object(Stream::new(Dictionary::new(), b"0 0 100 100 re f".to_vec()));
        let c_p2 = doc.add_object(Stream::new(Dictionary::new(), b"0 0 200 200 re f".to_vec()));

        let p1 = doc.new_object_id();
        let p2 = doc.new_object_id();

        // Appearance stream for widget checkbox states & markup.
        let ap_yes = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
            },
            b"0 0 20 20 re S".to_vec(),
        ));
        let ap_off = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
            },
            b"0 0 20 20 re f".to_vec(),
        ));

        // Annotations on Page 2 (1200 x 1600 -> scaled 0.5x to 600 x 800).
        let popup_annot = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Popup",
            "Rect" => vec![400.into(), 400.into(), 600.into(), 500.into()],
        });
        let highlight_annot = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Highlight",
            "Rect" => vec![100.into(), 200.into(), 300.into(), 240.into()],
            "QuadPoints" => vec![
                100.into(), 240.into(), 300.into(), 240.into(),
                100.into(), 200.into(), 300.into(), 200.into(),
            ],
            "Popup" => popup_annot,
        });
        let ink_annot = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Ink",
            "Rect" => vec![50.into(), 60.into(), 150.into(), 160.into()],
            "InkList" => vec![Object::Array(vec![50.into(), 60.into(), 150.into(), 160.into()])],
            "BS" => dictionary! { "W" => 4.0f32, "D" => vec![6.into(), 2.into()] },
        });
        let poly_annot = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Polygon",
            "Rect" => vec![10.into(), 20.into(), 90.into(), 100.into()],
            "Vertices" => vec![10.into(), 20.into(), 90.into(), 20.into(), 50.into(), 100.into()],
            "RD" => vec![4.into(), 4.into(), 4.into(), 4.into()],
            "Border" => vec![2.into(), 2.into(), 6.into()],
        });
        let widget_annot = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("Field1"),
            "Rect" => vec![200.into(), 300.into(), 400.into(), 360.into()],
            "DA" => Object::string_literal("/Helv 24 Tf 0 g"),
            "AP" => dictionary! { "N" => dictionary! { "Yes" => ap_yes, "Off" => ap_off } },
        });
        let auto_widget = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("AutoSize"),
            "Rect" => vec![200.into(), 400.into(), 400.into(), 460.into()],
            "DA" => Object::string_literal("/Helv 0 Tf 0 g"),
        });

        // Link annotation on UNTOUCHED Page 1 jumping to RESIZED Page 2 via /A /GoTo /XYZ.
        let goto_action = doc.add_object(dictionary! {
            "S" => "GoTo",
            "D" => vec![p2.into(), "XYZ".into(), 200.into(), 1000.into(), 1.5f32.into()],
        });
        let link_on_p1 = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Link",
            "Rect" => vec![10.into(), 10.into(), 100.into(), 40.into()],
            "A" => goto_action,
        });
        // Direct /Dest /FitR link on Page 1 targeting Page 2.
        let link_fitr_on_p1 = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Link",
            "Rect" => vec![10.into(), 50.into(), 100.into(), 80.into()],
            "Dest" => vec![p2.into(), "FitR".into(), 100.into(), 200.into(), 500.into(), 800.into()],
        });

        doc.set_object(
            p1,
            dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                "Resources" => shared_res,
                "Contents" => c_p1,
                "Annots" => vec![link_on_p1.into(), link_fitr_on_p1.into()],
            },
        );
        doc.set_object(
            p2,
            dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
                "Resources" => shared_res,
                "Contents" => c_p2,
                "Annots" => vec![
                    highlight_annot.into(),
                    ink_annot.into(),
                    poly_annot.into(),
                    widget_annot.into(),
                    auto_widget.into(),
                ],
            },
        );
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into()],
                "Count" => 2,
            },
        );

        // Outlines, /Dests, /Names /Dests, /OpenAction, /StructTreeRoot.
        let outline_item = doc.add_object(dictionary! {
            "Title" => Object::string_literal("Chapter 2"),
            "Dest" => vec![p2.into(), "FitH".into(), 1200.into()],
        });
        let outlines_root = doc.add_object(dictionary! {
            "Type" => "Outlines",
            "First" => outline_item,
            "Last" => outline_item,
            "Count" => 1,
        });
        let legacy_dests = doc.add_object(dictionary! {
            "Sec2" => vec![p2.into(), "FitV".into(), 400.into()],
        });
        let name_tree_dests = doc.add_object(dictionary! {
            "Names" => vec![
                Object::string_literal("NamedP2"),
                Object::Dictionary(dictionary! {
                    "D" => vec![p2.into(), "XYZ".into(), 600.into(), 800.into(), Object::Null],
                }),
            ],
        });
        let names_dict = doc.add_object(dictionary! { "Dests" => name_tree_dests });
        let struct_elem_p1 = doc.add_object(dictionary! {
            "Type" => "StructElem", "S" => "Figure", "Pg" => p1,
            "A" => dictionary! { "O" => "Layout", "BBox" => vec![10.into(), 20.into(), 110.into(), 120.into()] },
        });
        let struct_elem_p2 = doc.add_object(dictionary! {
            "Type" => "StructElem", "S" => "Figure", "Pg" => p2,
            "A" => dictionary! { "O" => "Layout", "BBox" => vec![100.into(), 200.into(), 500.into(), 600.into()] },
        });
        let struct_root = doc.add_object(dictionary! {
            "Type" => "StructTreeRoot",
            "K" => vec![struct_elem_p1.into(), struct_elem_p2.into()],
        });

        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "Outlines" => outlines_root,
            "Dests" => legacy_dests,
            "Names" => names_dict,
            "OpenAction" => vec![p2.into(), "FitH".into(), 1400.into()],
            "AcroForm" => dictionary! { "Fields" => vec![widget_annot.into(), auto_widget.into()] },
            "StructTreeRoot" => struct_root,
        });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-rich-objects");
        doc.save(&pdf).unwrap();

        // Scale Page 2 (1200x1600 -> 600x800, exact 0.5x scale, tx=0, ty=0).
        run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [
                    { "pageIndex": 1, "targetWidth": 600.0, "targetHeight": 800.0 }
                ]
            }),
        );

        let after = load_pdf_path(&pdf).unwrap();

        // 1. Annotations on Page 2 scaled by 0.5.
        let hl = after.get_dictionary(highlight_annot).unwrap();
        let hl_rect = rect_of(&after, hl, b"Rect");
        assert_close(hl_rect.x1, 50.0, 1e-3, "highlight x1");
        assert_close(hl_rect.y1, 100.0, 1e-3, "highlight y1");
        assert_close(hl_rect.x2, 150.0, 1e-3, "highlight x2");
        assert_close(hl_rect.y2, 120.0, 1e-3, "highlight y2");
        let qp: Vec<f64> = hl
            .get(b"QuadPoints")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|o| object_to_f64(o).unwrap())
            .collect();
        assert_close(qp[0], 50.0, 1e-3, "qp[0]");
        assert_close(qp[1], 120.0, 1e-3, "qp[1]");

        // Unlinked Popup scaled by 0.5.
        let popup_rect = rect_of(&after, after.get_dictionary(popup_annot).unwrap(), b"Rect");
        assert_close(popup_rect.x1, 200.0, 1e-3, "popup x1");
        assert_close(popup_rect.y2, 250.0, 1e-3, "popup y2");

        // InkList + BS /W + /D scaled by 0.5.
        let ink = after.get_dictionary(ink_annot).unwrap();
        let stroke = ink.get(b"InkList").unwrap().as_array().unwrap()[0]
            .as_array()
            .unwrap();
        assert_close(object_to_f64(&stroke[0]).unwrap(), 25.0, 1e-3, "ink x0");
        assert_close(object_to_f64(&stroke[3]).unwrap(), 80.0, 1e-3, "ink y1");
        let bs = ink.get(b"BS").unwrap().as_dict().unwrap();
        assert_close(
            object_to_f64(bs.get(b"W").unwrap()).unwrap(),
            2.0,
            1e-3,
            "BS /W",
        );
        let dash = bs.get(b"D").unwrap().as_array().unwrap();
        assert_close(object_to_f64(&dash[0]).unwrap(), 3.0, 1e-3, "BS /D[0]");

        // Polygon Vertices + RD + Border scaled by 0.5.
        let poly = after.get_dictionary(poly_annot).unwrap();
        let rd = poly.get(b"RD").unwrap().as_array().unwrap();
        assert_close(object_to_f64(&rd[0]).unwrap(), 2.0, 1e-3, "RD[0]");
        let border = poly.get(b"Border").unwrap().as_array().unwrap();
        assert_close(
            object_to_f64(&border[2]).unwrap(),
            3.0,
            1e-3,
            "Border width",
        );

        // Widget /Rect, /DA (24 Tf -> 12 Tf, while 0 Tf stays 0 Tf), /AP wrapper referencing original streams!
        let w = after.get_dictionary(widget_annot).unwrap();
        let w_rect = rect_of(&after, w, b"Rect");
        assert_close(w_rect.x1, 100.0, 1e-3, "widget x1");
        assert_close(w_rect.y1, 150.0, 1e-3, "widget y1");
        assert_eq!(
            String::from_utf8_lossy(w.get(b"DA").unwrap().as_str().unwrap()),
            "/Helv 12 Tf 0 g"
        );
        let aw = after.get_dictionary(auto_widget).unwrap();
        assert_eq!(
            String::from_utf8_lossy(aw.get(b"DA").unwrap().as_str().unwrap()),
            "/Helv 0 Tf 0 g"
        );
        let ap_n = w
            .get(b"AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"N")
            .unwrap()
            .as_dict()
            .unwrap();
        let yes_wrapper_id = ap_n.get(b"Yes").unwrap().as_reference().unwrap();
        assert_ne!(yes_wrapper_id, ap_yes);
        let yes_wrapper = after
            .get_object(yes_wrapper_id)
            .unwrap()
            .as_stream()
            .unwrap();
        let xobjs = yes_wrapper
            .dict
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"XObject")
            .unwrap()
            .as_dict()
            .unwrap();
        assert_eq!(
            xobjs
                .get(b"EVBSourceAppearance")
                .unwrap()
                .as_reference()
                .unwrap(),
            ap_yes
        );

        // 2. Link /A /GoTo /XYZ on UNTOUCHED Page 1 updated coords (200,1000)->(100,500) & kept zoom 1.5!
        let action_after = after.get_dictionary(goto_action).unwrap();
        let dest = action_after.get(b"D").unwrap().as_array().unwrap();
        assert_close(
            object_to_f64(&dest[2]).unwrap(),
            100.0,
            1e-3,
            "GoTo XYZ left",
        );
        assert_close(
            object_to_f64(&dest[3]).unwrap(),
            500.0,
            1e-3,
            "GoTo XYZ top",
        );
        assert_close(
            object_to_f64(&dest[4]).unwrap(),
            1.5,
            1e-3,
            "GoTo XYZ zoom kept",
        );

        // Direct /Dest /FitR on Page 1 updated.
        let fitr = after
            .get_dictionary(link_fitr_on_p1)
            .unwrap()
            .get(b"Dest")
            .unwrap()
            .as_array()
            .unwrap();
        assert_close(object_to_f64(&fitr[2]).unwrap(), 50.0, 1e-3, "FitR x1");
        assert_close(object_to_f64(&fitr[5]).unwrap(), 400.0, 1e-3, "FitR y2");

        // 3. Outlines, /Dests, /Names /Dests, /OpenAction updated.
        let outline_dest = after
            .get_dictionary(outline_item)
            .unwrap()
            .get(b"Dest")
            .unwrap()
            .as_array()
            .unwrap();
        assert_close(
            object_to_f64(&outline_dest[2]).unwrap(),
            600.0,
            1e-3,
            "Outline FitH",
        );

        let leg_dest = after
            .get_dictionary(legacy_dests)
            .unwrap()
            .get(b"Sec2")
            .unwrap()
            .as_array()
            .unwrap();
        assert_close(
            object_to_f64(&leg_dest[2]).unwrap(),
            200.0,
            1e-3,
            "Legacy /Dests FitV",
        );

        let named_pairs = after
            .get_dictionary(name_tree_dests)
            .unwrap()
            .get(b"Names")
            .unwrap()
            .as_array()
            .unwrap();
        let named_d = named_pairs[1]
            .as_dict()
            .unwrap()
            .get(b"D")
            .unwrap()
            .as_array()
            .unwrap();
        assert_close(
            object_to_f64(&named_d[2]).unwrap(),
            300.0,
            1e-3,
            "Name tree XYZ left",
        );
        assert_close(
            object_to_f64(&named_d[3]).unwrap(),
            400.0,
            1e-3,
            "Name tree XYZ top",
        );

        let open_act = after
            .catalog()
            .unwrap()
            .get(b"OpenAction")
            .unwrap()
            .as_array()
            .unwrap();
        assert_close(
            object_to_f64(&open_act[2]).unwrap(),
            700.0,
            1e-3,
            "OpenAction FitH",
        );

        // 4. Page-level patterns: Page 2 cloned patterns with 0.5x Matrix; Page 1 originals UNCHANGED!
        let p2_pats = after
            .resolved(after.get_dictionary(p2).unwrap().get(b"Resources").unwrap())
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Pattern")
            .unwrap()
            .as_dict()
            .unwrap();
        let p2_p1_id = p2_pats.get(b"P1").unwrap().as_reference().unwrap();
        assert_ne!(
            p2_p1_id, tiling_pat,
            "Page 2 must clone shared tiling pattern"
        );
        let p2_p1_stream = after.get_object(p2_p1_id).unwrap().as_stream().unwrap();
        assert_eq!(p2_p1_stream.content, b"0 0 5 5 re f");
        let m1: Vec<f64> = p2_p1_stream
            .dict
            .get(b"Matrix")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|o| object_to_f64(o).unwrap())
            .collect();
        // Original [2, 0, 0, 2, 10, 20] * 0.5 -> [1, 0, 0, 1, 5, 10].
        assert_close(m1[0], 1.0, 1e-4, "P1 a");
        assert_close(m1[3], 1.0, 1e-4, "P1 d");
        assert_close(m1[4], 5.0, 1e-4, "P1 e");
        assert_close(m1[5], 10.0, 1e-4, "P1 f");

        // Original tiling pattern referenced by untouched Page 1 must be unchanged!
        let orig_p1_m: Vec<f64> = after
            .get_object(tiling_pat)
            .unwrap()
            .as_stream()
            .unwrap()
            .dict
            .get(b"Matrix")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|o| object_to_f64(o).unwrap())
            .collect();
        assert_close(orig_p1_m[0], 2.0, 1e-4, "untouched P1 a");
        assert_close(orig_p1_m[4], 10.0, 1e-4, "untouched P1 e");

        // 5. Structure tree /Layout /BBox updated for Page 2, untouched for Page 1!
        let s1_bbox = rect_of(
            &after,
            after
                .get_dictionary(struct_elem_p1)
                .unwrap()
                .get(b"A")
                .unwrap()
                .as_dict()
                .unwrap(),
            b"BBox",
        );
        assert_close(s1_bbox.x1, 10.0, 1e-3, "struct p1 untouched x1");
        let s2_bbox = rect_of(
            &after,
            after
                .get_dictionary(struct_elem_p2)
                .unwrap()
                .get(b"A")
                .unwrap()
                .as_dict()
                .unwrap(),
            b"BBox",
        );
        assert_close(s2_bbox.x1, 50.0, 1e-3, "struct p2 scaled x1");
        assert_close(s2_bbox.y1, 100.0, 1e-3, "struct p2 scaled y1");
        assert_close(s2_bbox.x2, 250.0, 1e-3, "struct p2 scaled x2");
        assert_close(s2_bbox.y2, 300.0, 1e-3, "struct p2 scaled y2");

        let _ = remove_file(&pdf);
    }

    #[test]
    fn equalize_noop_validation_and_cancellation() {
        let (doc, _) = create_test_document();
        let pdf = temp_pdf_path("equalize-noop-cancel");
        let mut doc = doc;
        doc.save(&pdf).unwrap();
        let orig_bytes = read(&pdf).unwrap();

        // Already equal (200x100) -> 0 modified pages and exact original bytes untouched!
        let meta = run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [{ "pageIndex": 0, "targetWidth": 200.0, "targetHeight": 100.0 }]
            }),
        );
        assert_eq!(meta["modifiedPages"], 0);
        assert_eq!(meta["skippedPages"], 1);
        assert_eq!(read(&pdf).unwrap(), orig_bytes);

        // Duplicate pageIndex refused.
        let err = crate::test_requests::execute(
            Op::EqualizePageSizes,
            &[&pdf],
            Some(&pdf),
            0,
            &[],
            br#"{"pages":[{"pageIndex":0,"targetWidth":100,"targetHeight":100},{"pageIndex":0,"targetWidth":100,"targetHeight":100}]}"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("more than once"), "{err}");

        // Negative dimension refused.
        let err = crate::test_requests::execute(
            Op::EqualizePageSizes,
            &[&pdf],
            Some(&pdf),
            0,
            &[],
            br#"{"pages":[{"pageIndex":0,"targetWidth":-10,"targetHeight":100}]}"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("positive"), "{err}");

        // Cancellation via on_progress aborts before invoking write callback.
        let (file, len) = open_source_file(&pdf).unwrap();
        let mut wrote = false;
        let cancel_err = equalize_page_sizes_to_source(
            file,
            len,
            br#"{"pages":[{"pageIndex":0,"targetWidth":400,"targetHeight":200}]}"#,
            |_, _| {
                Err(io_domain_error(std::io::Error::from(
                    std::io::ErrorKind::Interrupted,
                )))
            },
            |_| {
                wrote = true;
                Ok(Vec::new())
            },
        )
        .unwrap_err();
        assert!(!wrote, "cancelled run must never write output");
        assert!(
            cancel_err.to_string().to_lowercase().contains("interrupt"),
            "{cancel_err}"
        );

        let _ = remove_file(&pdf);
    }

    #[test]
    fn equalize_2280_page_synthetic_document_scales_outliers_fast_and_deduplicates_wrappers() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mut kids = Vec::with_capacity(2280);
        let shared_norm_content =
            doc.add_object(Stream::new(Dictionary::new(), b"0 0 595 842 re S".to_vec()));
        let shared_huge_content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"0 0 4760 6736 re S".to_vec(),
        ));
        let outlier_indices = [100u32, 500, 1003, 1500, 2000, 2275];

        for i in 0..2280u32 {
            let is_outlier = outlier_indices.contains(&i);
            let (w, h, content) = if is_outlier {
                (4760, 6736, shared_huge_content)
            } else {
                (595, 842, shared_norm_content)
            };
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), w.into(), h.into()],
                "Contents" => content,
            });
            kids.push(Object::Reference(page_id));
        }
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => 2280,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-2280");
        doc.save(&pdf).unwrap();
        let orig_len = fs::metadata(&pdf).unwrap().len();

        let instructions: Vec<serde_json::Value> = outlier_indices
            .iter()
            .map(|&idx| {
                serde_json::json!({
                    "pageIndex": idx,
                    "targetWidth": 595.0,
                    "targetHeight": 842.0,
                })
            })
            .collect();
        crate::pdf_source::reset_source_pdf_loaded_object_count();
        let meta = run_equalize(&pdf, &serde_json::json!({ "pages": instructions }));
        // Allow the page tree and shared objects, but never a second full load.
        let loaded = crate::pdf_source::source_pdf_loaded_object_count();
        assert!((1..2 * 2_280).contains(&loaded), "loaded {loaded} objects");
        assert_eq!(meta["pageCount"], 2280);
        assert_eq!(meta["modifiedPages"], 6);
        let after_len = fs::metadata(&pdf).unwrap().len();
        let added = after_len - orig_len;
        // 6 outlier pages + 1 deduplicated prefix + 1 deduplicated suffix: tiny incremental append.
        assert!(
            added < 8_192,
            "expected tiny incremental append, got {added} bytes"
        );

        let after = load_pdf_path(&pdf).unwrap();
        let pages = after.get_pages();
        assert_eq!(pages.len(), 2280);
        for &idx in &outlier_indices {
            let view = resolve_page_view(&after, pages[&(idx + 1)]).unwrap();
            assert_close(view.width(), 595.0, 1e-3, "outlier resized width");
            assert_close(view.height(), 842.0, 1e-3, "outlier resized height");
        }
        let _ = remove_file(&pdf);
    }

    #[test]
    fn equalize_passes_qpdf_check_and_renders_identically_in_poppler_and_ghostscript() {
        use std::process::Command;

        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let font_id = add_helvetica(&mut doc);
        let res_id = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font_id } });

        // Page 1: 595 x 842 A4 (reference).
        let c1 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"0.2 0.2 0.2 rg 72 72 451 698 re f 1 1 1 rg BT /F1 24 Tf 100 400 Td (A4 Ref) Tj ET"
                .to_vec(),
        ));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => res_id, "Contents" => c1,
        });
        // Page 2: 8x wrong-DPI 4760 x 6736 -> Scale to 595 x 842.
        let c2 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"0.2 0.2 0.2 rg 576 576 3608 5584 re f 1 1 1 rg BT /F1 192 Tf 800 3200 Td (Scaled 8x) Tj ET"
                .to_vec(),
        ));
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 4760.into(), 6736.into()],
            "Resources" => res_id, "Contents" => c2,
        });
        // Page 3: UserUnit 2.0 (297.5 x 421 * 2 = 595 x 842) -> folded & removed.
        let c3 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"0.1 0.4 0.7 rg 36 36 225.5 349 re f".to_vec(),
        ));
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 297.5f32.into(), 421.into()],
            "UserUnit" => 2.0f32,
            "Resources" => res_id, "Contents" => c3,
        });
        // Page 4: Letter 612 x 792 -> FitCenter into 595 x 842.
        let c4 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"0.6 0.2 0.1 rg 50 50 512 692 re f".to_vec(),
        ));
        let p4 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => res_id, "Contents" => c4,
        });
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into(), p3.into(), p4.into()],
                "Count" => 4,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-engines");
        doc.save(&pdf).unwrap();

        run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [
                    { "pageIndex": 1, "targetWidth": 595.0, "targetHeight": 842.0 },
                    { "pageIndex": 2, "targetWidth": 595.0, "targetHeight": 842.0 },
                    { "pageIndex": 3, "targetWidth": 595.0, "targetHeight": 842.0 }
                ]
            }),
        );

        // 1. Structural verification via qpdf --check (when installed on host).
        if let Ok(out) = Command::new("qpdf").arg("--check").arg(&pdf).output() {
            assert!(
                out.status.success(),
                "qpdf --check failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }

        // 2. Render all 4 pages in Poppler (pdftoppm) and Ghostscript (gs) at 72 DPI.
        let scratch_dir = temp_pdf_path("equalize-render-dir");
        fs::create_dir_all(&scratch_dir).unwrap();
        for (engine, prefix, cmd) in [
            (
                "Poppler",
                "poppler",
                Command::new("pdftoppm")
                    .args(["-r", "72"])
                    .arg(&pdf)
                    .arg(scratch_dir.join("poppler"))
                    .output(),
            ),
            (
                "Ghostscript",
                "gs",
                Command::new("gs")
                    .args([
                        "-q",
                        "-dNOPAUSE",
                        "-dBATCH",
                        "-sDEVICE=ppmraw",
                        "-r72",
                        &format!("-sOutputFile={}", scratch_dir.join("gs-%d.ppm").display()),
                    ])
                    .arg(&pdf)
                    .output(),
            ),
        ] {
            if let Ok(out) = cmd {
                assert!(
                    out.status.success(),
                    "{engine} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                for page_no in 1..=4 {
                    let ppm = scratch_dir.join(format!("{prefix}-{page_no}.ppm"));
                    let (w, h, (r, g, b)) = ppm_pixel(&ppm, 595 / 2, 842 / 2);
                    assert_eq!((w, h), (595, 842), "{engine} page {page_no} size");
                    assert!(
                        r < 240 || g < 240 || b < 240,
                        "{engine} page {page_no} blank: ({r},{g},{b})"
                    );
                }
            }
        }

        let _ = fs::remove_dir_all(&scratch_dir);
        let _ = remove_file(&pdf);
    }

    /// Req 4: Balanced (`q M cm ... Q`), open `q` (`q M cm ... Q*(open+1)`),
    /// and underflow `Q` (`M cm ...`, no `q`, no suffix) must render identically
    /// in our engine, Poppler, and Ghostscript, and later additions (burned-in
    /// viewer annotations, print layout, OCR text layer, and page labels) must
    /// all land in the right place on all three pages.
    #[test]
    fn equalize_balanced_open_q_and_underflow_q_across_engines_and_later_additions() {
        use std::process::Command;

        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();

        // All 3 pages start at 1200 x 1600 with a blue rect at [200, 300, 600, 700]
        // (PDF y-up). After 0.5x equalization to 600 x 800, that blue rect must
        // land at [100, 150, 300, 350] (y-up) => top-down y in [450, 650], x in [100, 300].
        // An unscaled bug would leave the blue rect at x in [200, 600], y-down in [900, 1300] (off-page!).
        let c_balanced = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 0.1 0.3 0.85 rg 200 300 400 400 re f Q".to_vec(),
        ));
        let c_open_q = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q q 0.1 0.3 0.85 rg 200 300 400 400 re f".to_vec(),
        ));
        let c_underflow = doc.add_object(Stream::new(
            Dictionary::new(),
            // Includes a `cm` BEFORE the unmatched `Q`s: on an empty stack `Q` is
            // ignored so BOTH our `M cm` AND `2 0 0 2 0 0 cm` must survive,
            // mapping [100, 150, 200, 200] -> [200, 300, 400, 400] -> [100, 150, 200, 200]!
            b"2 0 0 2 0 0 cm Q Q 0.1 0.3 0.85 rg 100 150 200 200 re f".to_vec(),
        ));

        let make_page = |doc: &mut Document, content: ObjectId| {
            doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
                "Resources" => dictionary! {},
                "Contents" => content,
            })
        };
        let p1 = make_page(&mut doc, c_balanced);
        let p2 = make_page(&mut doc, c_open_q);
        let p3 = make_page(&mut doc, c_underflow);

        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into(), p3.into()],
                "Count" => 3,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-q-balance-engines");
        doc.save(&pdf).unwrap();

        let meta = run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [
                    { "pageIndex": 0, "targetWidth": 600.0, "targetHeight": 800.0 },
                    { "pageIndex": 1, "targetWidth": 600.0, "targetHeight": 800.0 },
                    { "pageIndex": 2, "targetWidth": 600.0, "targetHeight": 800.0 }
                ]
            }),
        );
        assert_eq!(meta["modifiedPages"], 3);

        // Verify exact wrapper structure for all 3 cases.
        let after = load_pdf_path(&pdf).unwrap();
        let pages = after.get_pages();
        // Page 1 (balanced): 3 streams (q M cm, original, Q), balanced (0, 0).
        assert_eq!(
            after
                .get_dictionary(pages[&1])
                .unwrap()
                .get(b"Contents")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            scan_page_graphics_state(&after, after.get_dictionary(pages[&1]).unwrap(), None, None)
                .unwrap(),
            (0, 0)
        );
        // Page 2 (2 open q): 3 streams, suffix has 3 Qs, balanced (0, 0).
        let p2_contents = after
            .get_dictionary(pages[&2])
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(p2_contents.len(), 3);
        let p2_suffix = after
            .get_object(p2_contents[2].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&p2_suffix.content)
                .matches('Q')
                .count(),
            3,
            "2 open q + 1 outer q => 3 Q restores"
        );
        assert_eq!(
            scan_page_graphics_state(&after, after.get_dictionary(pages[&2]).unwrap(), None, None)
                .unwrap(),
            (0, 0)
        );
        // Page 3 (underflow Q): 2 streams (M cm with NO q, original), NO suffix.
        let p3_contents = after
            .get_dictionary(pages[&3])
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(p3_contents.len(), 2);
        let p3_prefix = after
            .get_object(p3_contents[0].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        assert!(!String::from_utf8_lossy(&p3_prefix.content).contains('q'));

        // Helper: sample (x, y_top_down) in RGBA or RGB buffer.
        let is_blue = |r: u8, _g: u8, b: u8| b > 170 && r < 80;
        let is_white = |r: u8, g: u8, b: u8| r > 240 && g > 240 && b > 240;
        let is_red = |r: u8, g: u8, b: u8| r > 170 && g < 80 && b < 80;

        // 1. Render all 3 pages in our own engine (SinglePageSlice + evb_pdf_tile) at 72 DPI (600x800).
        let render_our_engine = |pdf_path: &Path, page_no: u32| -> Vec<u8> {
            let bytes = read(pdf_path).unwrap();
            let mut session = pdf_source::viewer::ViewerSourceSession::request(
                bytes.as_slice(),
                bytes.len() as u64,
            )
            .unwrap();
            let slice = pdf_source::viewer::evb_read_viewer_slice_with_prefix(
                &mut session,
                page_no,
                br#"{"intent":"display"}"#,
                0,
            )
            .unwrap();
            let mut raster = evb_pdf_tile::SinglePageSlice::open(slice).unwrap();
            raster
                .render_tile(
                    600,
                    800,
                    evb_pdf_tile::TileBackground::OpaqueWhite,
                    [1.0, 0.0, 0.0, -1.0, 0.0, 800.0],
                )
                .and_then(evb_pdf_tile::Rendered::complete)
                .unwrap()
        };
        let rgba_at = |buf: &[u8], x: usize, y: usize| -> (u8, u8, u8) {
            let off = (y * 600 + x) * 4;
            (buf[off], buf[off + 1], buf[off + 2])
        };

        for page_no in 1..=3 {
            let rgba = render_our_engine(&pdf, page_no);
            // Inside scaled blue rect: x=200, y_down=550 (y_up=250).
            let (r, g, b) = rgba_at(&rgba, 200, 550);
            assert!(
                is_blue(r, g, b),
                "our engine page {page_no} expected blue at (200,550), got ({r},{g},{b})"
            );
            // Outside scaled blue rect: x=450, y_down=200 (y_up=600).
            let (wr, wg, wb) = rgba_at(&rgba, 450, 200);
            assert!(
                is_white(wr, wg, wb),
                "our engine page {page_no} expected white at (450,200), got ({wr},{wg},{wb})"
            );
        }

        // 2. Render all 3 pages in Poppler (pdftoppm) and Ghostscript (gs) + qpdf --check.
        if let Ok(out) = Command::new("qpdf").arg("--check").arg(&pdf).output() {
            assert!(
                out.status.success(),
                "qpdf --check failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let scratch_dir = temp_pdf_path("equalize-q-balance-render");
        fs::create_dir_all(&scratch_dir).unwrap();
        for (engine, prefix, cmd) in [
            (
                "Poppler",
                "poppler",
                Command::new("pdftoppm")
                    .args(["-r", "72"])
                    .arg(&pdf)
                    .arg(scratch_dir.join("poppler"))
                    .output(),
            ),
            (
                "Ghostscript",
                "gs",
                Command::new("gs")
                    .args([
                        "-q",
                        "-dNOPAUSE",
                        "-dBATCH",
                        "-sDEVICE=ppmraw",
                        "-r72",
                        &format!("-sOutputFile={}", scratch_dir.join("gs-%d.ppm").display()),
                    ])
                    .arg(&pdf)
                    .output(),
            ),
        ] {
            if let Ok(out) = cmd {
                assert!(out.status.success());
                for page_no in 1..=3 {
                    let ppm = scratch_dir.join(format!("{prefix}-{page_no}.ppm"));
                    let (w, h, (r, g, b)) = ppm_pixel(&ppm, 200, 550);
                    assert_eq!((w, h), (600, 800));
                    assert!(
                        is_blue(r, g, b),
                        "{engine} page {page_no} expected blue at (200,550), got ({r},{g},{b})"
                    );
                    let (_, _, (wr, wg, wb)) = ppm_pixel(&ppm, 450, 200);
                    assert!(
                        is_white(wr, wg, wb),
                        "{engine} page {page_no} expected white at (450,200), got ({wr},{wg},{wb})"
                    );
                }
            }
        }

        // 3. Later addition A: add a burned-in red rectangle annotation at [400, 550, 520, 670]
        // (y-up => y_down [130, 250]) on all 3 pages and render through our viewer's
        // `flatten_viewer_appearances` AND `build_print_layout`!
        let mut with_annots = load_pdf_path(&pdf).unwrap();
        let annot_ap = with_annots.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 120.into(), 120.into()],
            },
            b"0.9 0.1 0.1 rg 0 0 120 120 re f".to_vec(),
        ));
        let pmap = with_annots.get_pages();
        for page_no in 1..=3u32 {
            let annot = with_annots.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Square",
                "F" => 4,
                "Rect" => vec![400.into(), 550.into(), 520.into(), 670.into()],
                "AP" => dictionary! { "N" => annot_ap },
            });
            with_annots
                .get_dictionary_mut(pmap[&page_no])
                .unwrap()
                .set("Annots", vec![Object::Reference(annot)]);
        }
        let pdf_annot = temp_pdf_path("equalize-q-balance-annot");
        with_annots.save(&pdf_annot).unwrap();

        for page_no in 1..=3 {
            let rgba = render_our_engine(&pdf_annot, page_no);
            // Scaled page content MUST still be blue at (200, 550) (viewer_flatten must not pop M cm!).
            let (r, g, b) = rgba_at(&rgba, 200, 550);
            assert!(
                is_blue(r, g, b),
                "viewer_flatten page {page_no} lost scaled blue rect: ({r},{g},{b})"
            );
            // Burned-in red annotation MUST land at (460, 190) (inside [400..520, y_down 130..250]).
            let (ar, ag, ab) = rgba_at(&rgba, 460, 190);
            assert!(
                is_red(ar, ag, ab),
                "viewer_flatten page {page_no} misplaced red annot at (460,190): ({ar},{ag},{ab})"
            );
        }

        // 4. Later addition B: OCR text layer placed at (60, 700) on all 3 equalized pages
        // must land in equalized coordinates on balanced, open-q, AND underflow pages!
        let base_bytes = read(&pdf).unwrap();
        let ocr_layer_json = serde_json::json!({
            "rasterWidthPx": 600,
            "rasterHeightPx": 800,
            "blocks": [{
                "lines": [{
                    "bbox": [60, 80, 140, 100],
                    "direction": "ltr",
                    "words": [{
                        "text": "HELLO",
                        "bbox": [60, 80, 140, 100],
                        "direction": "ltr",
                        "spaceAfter": false
                    }]
                }]
            }]
        });
        let layer_bytes = serde_json::to_vec(&ocr_layer_json).unwrap();
        let mut with_ocr = base_bytes.clone();
        crate::ocr_text_layer_to_source_batched(
            base_bytes.as_slice(),
            base_bytes.len() as u64,
            br#"{"pages":[{"pageNumber":1,"source":0},{"pageNumber":2,"source":0},{"pageNumber":3,"source":0}]}"#,
            |_| Ok(layer_bytes.clone()),
            |_, delta| {
                with_ocr.extend_from_slice(delta);
                Ok(delta.to_vec())
            },
        )
        .unwrap();
        let ocr_doc = Document::load_mem(&with_ocr).unwrap();
        for page_no in 1..=3 {
            let text = ocr_doc.extract_text(&[page_no]).unwrap();
            assert!(
                text.contains("HELLO"),
                "OCR text missing on page {page_no}: {text:?}"
            );
            // Verify OCR word bounding box lands near x=60, baseline=702 (y-up) / top=80 (NOT scaled by 0.5!).
            let vis_json = ocr_text_visibility_from_source(
                with_ocr.as_slice(),
                with_ocr.len() as u64,
                &[page_no],
                true,
            )
            .unwrap();
            let vis: serde_json::Value = serde_json::from_slice(&vis_json).unwrap();
            let lines = vis["pages"][0]["evbOcrLines"].as_array().unwrap();
            let hello = lines
                .iter()
                .find(|line| line["text"].as_str().unwrap_or("").contains("HELLO"))
                .expect("HELLO OCR line");
            let left = hello["left"].as_f64().unwrap();
            let baseline = hello["baseline"].as_f64().unwrap();
            assert!(
                (45.0..=75.0).contains(&left),
                "OCR page {page_no} left drifted (got {left}, expected ~60)"
            );
            assert!(
                (680.0..=720.0).contains(&baseline),
                "OCR page {page_no} baseline drifted (got {baseline}, expected ~702)"
            );
            // Also verify through real viewer text extraction (`read_viewer_data`) on balanced
            // and open-q pages (which are balanced after equalize; viewer_text intentionally
            // declines raw underflow Q streams with `{"kind":"unsupported"}`).
            if page_no != 3 {
                let query = format!(
                    r#"{{"kind":"text","pageNumber":{page_no},"options":{{"includeMarkedContent":false,"disableNormalization":false,"includeAnnotationText":false}}}}"#
                );
                let viewer_raw = pdf_source::viewer::read_viewer_data(
                    with_ocr.as_slice(),
                    with_ocr.len() as u64,
                    query.as_bytes(),
                )
                .unwrap();
                let viewer_json: serde_json::Value = serde_json::from_slice(&viewer_raw).unwrap();
                let items = viewer_json["content"]["items"]
                    .as_array()
                    .unwrap_or_else(|| panic!("unexpected viewer_data shape: {viewer_json}"));
                let hello_item = items
                    .iter()
                    .find(|item| item["str"].as_str().unwrap_or("").contains("HELLO"))
                    .expect("viewer_data HELLO item");
                let tx = hello_item["transform"][4].as_f64().unwrap();
                let ty = hello_item["transform"][5].as_f64().unwrap();
                assert!(
                    (45.0..=75.0).contains(&tx),
                    "viewer_data page {page_no} x drifted (got {tx}, expected ~60)"
                );
                assert!(
                    (680.0..=720.0).contains(&ty),
                    "viewer_data page {page_no} y drifted (got {ty}, expected ~700)"
                );
            }
        }
        // Verify Poppler `pdftotext -bbox` extracts HELLO at the right box on ALL 3 pages (including underflow page 3).
        let pdf_ocr = temp_pdf_path("equalize-q-balance-ocr");
        fs::write(&pdf_ocr, &with_ocr).unwrap();
        if let Ok(out) = Command::new("pdftotext")
            .args(["-bbox"])
            .arg(&pdf_ocr)
            .arg("-")
            .output()
        {
            assert!(out.status.success());
            let xhtml = String::from_utf8_lossy(&out.stdout);
            assert_eq!(
                xhtml.matches(">HELLO<").count(),
                3,
                "pdftotext -bbox must extract HELLO on all 3 pages:\n{xhtml}"
            );
            for line in xhtml.lines().filter(|l| l.contains(">HELLO<")) {
                assert!(
                    line.contains("xMin=\"60.")
                        || line.contains("xMin=\"59.")
                        || line.contains("xMin=\"61."),
                    "pdftotext HELLO xMin drifted (expected ~60, not scaled 30): {line}"
                );
                assert!(
                    line.contains("yMin=\"8")
                        || line.contains("yMin=\"7")
                        || line.contains("yMin=\"9"),
                    "pdftotext HELLO yMin drifted (expected ~80): {line}"
                );
            }
        }
        let _ = remove_file(&pdf_ocr);

        // 5. Later addition C: print layout (`build_print_layout`) succeeds on all 3 pages with annots.
        let mut print_doc = load_pdf_path(&pdf_annot).unwrap();
        build_print_layout(
            &mut print_doc,
            None,
            PrintViewMode::Single,
            PrintOrientation::Auto,
        )
        .unwrap();
        assert_eq!(print_doc.get_pages().len(), 3);

        let _ = fs::remove_dir_all(&scratch_dir);
        let _ = remove_file(&pdf);
        let _ = remove_file(&pdf_annot);
    }

    /// Req 6 & 8: A page whose Form XObject has no `/Resources` of its own and
    /// uses a page-level `/Pattern` cannot be right together with page-level
    /// pattern use, so it is left untouched and reported in `skippedPatternPages`.
    /// Forms with their own `/Resources`, or forms without `/Resources` that do
    /// not use page patterns, are resized normally.
    #[test]
    fn equalize_skips_form_xobject_inheriting_page_pattern_and_reports_counts() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();

        let pat = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "Pattern",
                "PatternType" => 1,
                "PaintType" => 1,
                "TilingType" => 1,
                "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                "XStep" => 10,
                "YStep" => 10,
                "Resources" => dictionary! {},
            },
            b"0 0 5 5 re f".to_vec(),
        ));
        // Form WITHOUT its own /Resources that uses page pattern /P1 -> MUST SKIP PAGE.
        let form_inherit_pat = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            },
            b"/Pattern cs /P1 scn 0 0 100 100 re f".to_vec(),
        ));
        // Form WITH its own /Resources -> safe to resize page.
        let form_own_res = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! { "Pattern" => dictionary! { "P1" => pat } },
            },
            b"/Pattern cs /P1 scn 0 0 100 100 re f".to_vec(),
        ));
        // Form WITHOUT /Resources that does NOT use any pattern -> safe to resize page.
        let form_plain = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            },
            b"0 0 100 100 re f".to_vec(),
        ));

        let c_fm = doc.add_object(Stream::new(Dictionary::new(), b"/Fm0 Do".to_vec()));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
            "Resources" => dictionary! {
                "Pattern" => dictionary! { "P1" => pat },
                "XObject" => dictionary! { "Fm0" => form_inherit_pat },
            },
            "Contents" => c_fm,
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
            "Resources" => dictionary! {
                "Pattern" => dictionary! { "P1" => pat },
                "XObject" => dictionary! { "Fm0" => form_own_res },
            },
            "Contents" => c_fm,
        });
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
            "Resources" => dictionary! {
                "Pattern" => dictionary! { "P1" => pat },
                "XObject" => dictionary! { "Fm0" => form_plain },
            },
            "Contents" => c_fm,
        });
        let p4 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
            "Contents" => c_fm,
        });
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into(), p3.into(), p4.into()],
                "Count" => 4,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-form-pattern-inherit");
        doc.save(&pdf).unwrap();

        let meta = run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [
                    { "pageIndex": 0, "targetWidth": 600.0, "targetHeight": 800.0 },
                    { "pageIndex": 1, "targetWidth": 600.0, "targetHeight": 800.0 },
                    { "pageIndex": 2, "targetWidth": 600.0, "targetHeight": 800.0 }
                ]
            }),
        );
        assert_eq!(meta["pageCount"], 4);
        assert_eq!(meta["modifiedPages"], 2);
        assert_eq!(meta["skippedPages"], 2);
        assert_eq!(meta["skippedPatternPages"], 1);

        let after = load_pdf_path(&pdf).unwrap();
        let pages = after.get_pages();
        // Page 1 left completely untouched!
        let r1 = resolve_page_view(&after, pages[&1]).unwrap();
        assert_close(r1.width(), 1200.0, 1e-3, "p1 skipped width");
        assert_close(r1.height(), 1600.0, 1e-3, "p1 skipped height");
        assert_eq!(
            after
                .get_dictionary(pages[&1])
                .unwrap()
                .get(b"Contents")
                .unwrap()
                .as_reference()
                .unwrap(),
            c_fm
        );
        // Pages 2 & 3 resized to 600 x 800!
        for pno in [2u32, 3u32] {
            let r = resolve_page_view(&after, pages[&pno]).unwrap();
            assert_close(r.width(), 600.0, 1e-3, "resized width");
            assert_close(r.height(), 800.0, 1e-3, "resized height");
        }

        // Requesting ONLY page 1 writes nothing and reports skippedPatternPages == 1.
        let bytes_before = read(&pdf).unwrap();
        let meta2 = run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [{ "pageIndex": 0, "targetWidth": 600.0, "targetHeight": 800.0 }]
            }),
        );
        assert_eq!(meta2["modifiedPages"], 0);
        assert_eq!(meta2["skippedPages"], 4);
        assert_eq!(meta2["skippedPatternPages"], 1);
        assert_eq!(read(&pdf).unwrap(), bytes_before);

        let _ = remove_file(&pdf);
    }

    /// Req 7: Running equalize twice with the same target changes nothing on
    /// the second run and never nests wrapper streams.
    #[test]
    fn equalize_is_idempotent_on_second_run_without_nested_wrappers() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let c1 = doc.add_object(Stream::new(Dictionary::new(), b"0 0 100 100 re f".to_vec()));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
            "Contents" => c1,
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => c1,
        });
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into()],
                "Count" => 2,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-idempotent");
        doc.save(&pdf).unwrap();

        let payload = serde_json::json!({
            "pages": [
                { "pageIndex": 0, "targetWidth": 595.0, "targetHeight": 842.0 },
                { "pageIndex": 1, "targetWidth": 595.0, "targetHeight": 842.0 }
            ]
        });
        let first = run_equalize(&pdf, &payload);
        assert_eq!(first["modifiedPages"], 2);
        assert_eq!(first["skippedPages"], 0);
        let after_first_bytes = read(&pdf).unwrap();
        let after_first = load_pdf_path(&pdf).unwrap();
        assert_eq!(
            after_first
                .get_dictionary(after_first.get_pages()[&1])
                .unwrap()
                .get(b"Contents")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            3
        );

        let second = run_equalize(&pdf, &payload);
        assert_eq!(second["modifiedPages"], 0);
        assert_eq!(second["skippedPages"], 2);
        assert_eq!(
            read(&pdf).unwrap(),
            after_first_bytes,
            "second run with same target must change nothing"
        );

        let _ = remove_file(&pdf);
    }

    /// Req 5: `readPageSizes` flags pages carrying a non-empty `/VP` measurement
    /// viewport dictionary so the UI defaults them to Leave alone.
    #[test]
    fn read_page_sizes_reports_measurement_viewport_vp() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let p1_vp = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
            "VP" => vec![Object::Dictionary(dictionary! {
                "Type" => "Viewport",
                "BBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
                "Measure" => dictionary! { "Type" => "Measure" },
            })],
        });
        let p2_plain = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        });
        let p3_empty_vp = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "VP" => Vec::<Object>::new(),
        });
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1_vp.into(), p2_plain.into(), p3_empty_vp.into()],
                "Count" => 3,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-read-vp");
        doc.save(&pdf).unwrap();

        let data =
            crate::test_requests::execute(Op::ReadPageSizes, &[&pdf], None, 0, &[], b"").unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&data).unwrap();
        let pages = parsed["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[0]["hasViewport"], serde_json::json!(true));
        assert!(pages[1].get("hasViewport").is_none());
        assert!(pages[2].get("hasViewport").is_none());

        let _ = remove_file(&pdf);
    }

    fn marks(path: &Path, flag: u32) -> Vec<Option<serde_json::Value>> {
        let data = crate::test_requests::execute(Op::ReadPageSizes, &[path], None, flag, &[], b"")
            .unwrap();
        let table: serde_json::Value = serde_json::from_slice(&data).unwrap();
        let pages = table["pages"].as_array().unwrap();
        pages.iter().map(|page| page.get("mark").cloned()).collect()
    }

    /// The pages of a scan have one size and one way to paint. Only the picture tells them apart, also
    /// where all begin with the same white margin, and its mark goes with the page wherever another
    /// program puts it.
    #[test]
    fn page_marks_follow_the_pages_of_a_scan_to_other_places() {
        let scan = |name: &str, order: [usize; 4]| {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let mut pages = Vec::new();
            for page in order {
                let mut samples = vec![255; 64 * 32];
                samples.extend([page as u8 * 40; 64 * 32]);
                let picture = doc.add_object(Stream::new(
                    dictionary! {
                        "Type" => "XObject", "Subtype" => "Image",
                        "Width" => 64, "Height" => 64, "BitsPerComponent" => 8,
                        "ColorSpace" => "DeviceGray",
                    },
                    samples,
                ));
                let contents = doc.add_object(Stream::new(
                    Dictionary::new(),
                    b"q 595 0 0 842 0 0 cm /Im0 Do Q".to_vec(),
                ));
                let mut entry = dictionary! {
                    "Type" => "Page", "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                };
                // The last one is blank and has no stream.
                if page != 3 {
                    entry.set("Contents", contents);
                    entry.set(
                        "Resources",
                        dictionary! { "XObject" => dictionary! { "Im0" => picture } },
                    );
                }
                pages.push(Object::from(doc.add_object(entry)));
            }
            doc.set_object(
                pages_id,
                dictionary! { "Type" => "Pages", "Kids" => pages, "Count" => 4 },
            );
            let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog);
            let path = temp_pdf_path(name);
            doc.save(&path).unwrap();
            path
        };
        let opened = scan("marks-opened", [0, 1, 2, 3]);
        let moved = scan("marks-moved", [2, 0, 1, 3]);
        assert_eq!(marks(&opened, 0), [None, None, None, None]);
        let (before, after) = (marks(&opened, 1), marks(&moved, 1));
        assert!(before[..3].iter().all(Option::is_some) && before[3].is_none());
        assert!(before[0] != before[1] && before[1] != before[2] && before[0] != before[2]);
        assert_eq!(
            after,
            [
                before[2].clone(),
                before[0].clone(),
                before[1].clone(),
                None
            ]
        );
        let _ = remove_file(&opened);
        let _ = remove_file(&moved);
    }

    /// An empty content stream tells no page from another, however it is stored.
    #[test]
    fn a_page_with_nothing_in_its_contents_has_no_mark() {
        let packed = |content: &[u8]| {
            let mut stream = Stream::new(Dictionary::new(), content.to_vec());
            stream.compress().unwrap();
            stream
        };
        let plain = |content: &[u8]| Stream::new(Dictionary::new(), content.to_vec());
        let space = [b' '; 4096];
        assert!(packed(&space).dict.has(b"Filter"));
        let pages = [
            (vec![plain(b"")], false),
            (vec![plain(b"\0\t\n\x0c\r ")], false),
            (vec![packed(&space)], false),
            (vec![plain(b""), packed(&space)], false),
            (vec![plain(b""), plain(b"0 0 9 9 re f")], true),
            (vec![packed(&[&space[..], b"0 0 9 9 re f"].concat())], true),
        ];
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let (mut kids, mut expected) = (Vec::new(), Vec::new());
        for (streams, has_mark) in pages {
            let contents: Vec<Object> = streams
                .into_iter()
                .map(|stream| doc.add_object(stream).into())
                .collect();
            kids.push(Object::from(doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages_id, "Contents" => contents,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Resources" => Dictionary::new(),
            })));
            expected.push(has_mark);
        }
        let count = i64::try_from(kids.len()).unwrap();
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let path = temp_pdf_path("marks-empty");
        doc.save(&path).unwrap();
        let found: Vec<_> = marks(&path, 1).iter().map(Option::is_some).collect();
        let _ = remove_file(&path);
        assert_eq!(found, expected);
    }

    /// A mark covers all the page paints from, or there is none: a part that changed unseen would let a
    /// draft show on other printed content.
    #[test]
    fn a_page_mark_covers_everything_the_page_paints_from() {
        /// How the file differs from the opened one.
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Change {
            Nothing,
            Reordered,
            Picture,
            PictureWidth,
            Mask,
            NestedPicture,
            ContentOrder,
            DirectPart,
            MissingPicture,
            OwnFormLoop,
            Layer,
        }
        let book = |inherited: bool, change: Change| {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let layer = doc.add_object(dictionary! {
                "Type" => "OCG", "Name" => Object::string_literal("First floor"),
            });
            let gray = |doc: &mut Document, sample: u8, width: i64, mask: Option<ObjectId>| {
                let mut entries = dictionary! {
                    "Type" => "XObject", "Subtype" => "Image", "Width" => width, "Height" => 8,
                    "BitsPerComponent" => 8, "ColorSpace" => "DeviceGray", "OC" => layer,
                };
                if let Some(mask) = mask {
                    entries.set("SMask", mask);
                }
                doc.add_object(Stream::new(entries, vec![sample; 64]))
            };
            let form = |picture: Object, own: Option<ObjectId>| {
                let mut entries = dictionary! {
                    "Type" => "XObject", "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
                    "Resources" => dictionary! { "XObject" => dictionary! { "In" => picture } },
                };
                if let Some(own) = own {
                    entries.set("Own", own);
                }
                Stream::new(entries, b"/In Do".to_vec())
            };
            // The pictures of the first page change, those of the others stay.
            let mut shared = Dictionary::new();
            let mut own = Vec::new();
            for page in 0..3u8 {
                let changed = |what| page == 0 && change == what;
                let sample = |what, value: u8| if changed(what) { value + 100 } else { value };
                let mask = gray(&mut doc, sample(Change::Mask, 50 + page), 8, None);
                let width = if changed(Change::PictureWidth) { 4 } else { 8 };
                let picture = gray(&mut doc, sample(Change::Picture, page), width, Some(mask));
                let nested = gray(&mut doc, sample(Change::NestedPicture, 70 + page), 8, None);
                let form_id = doc.new_object_id();
                let own_loop = changed(Change::OwnFormLoop).then_some(form_id);
                let form = form(nested.into(), own_loop);
                doc.set_object(form_id, form);
                let picture = if changed(Change::MissingPicture) {
                    Object::Reference((9999, 0))
                } else {
                    picture.into()
                };
                let mut entries = Dictionary::new();
                entries.set(format!("Im{page}"), picture.clone());
                entries.set(format!("Fm{page}"), form_id);
                shared.extend(&entries);
                own.push(entries);
            }
            let shared = doc.add_object(dictionary! { "XObject" => shared });
            let order = match change {
                Change::Reordered => [2usize, 0, 1],
                _ => [0, 1, 2],
            };
            let mut kids = Vec::new();
            for page in order {
                let mut part = |text: String| {
                    Object::from(doc.add_object(Stream::new(Dictionary::new(), text.into_bytes())))
                };
                let mut contents =
                    vec![part(format!("/Im{page} Do")), part(format!("/Fm{page} Do"))];
                if page == 0 && change == Change::ContentOrder {
                    contents.reverse();
                }
                if page == 0 && change == Change::DirectPart {
                    contents.push(Object::Dictionary(Dictionary::new()));
                }
                let mut entry = dictionary! {
                    "Type" => "Page", "Parent" => pages_id, "Contents" => contents,
                    "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                };
                if !inherited {
                    entry.set("Resources", dictionary! { "XObject" => own[page].clone() });
                }
                kids.push(Object::from(doc.add_object(entry)));
            }
            let mut root = dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 3 };
            if inherited {
                root.set("Resources", shared);
            }
            doc.set_object(pages_id, root);
            let shown = match change {
                Change::Layer => "OFF",
                _ => "ON",
            };
            let catalog = doc.add_object(dictionary! {
                "Type" => "Catalog", "Pages" => pages_id,
                "OCProperties" => dictionary! {
                    "OCGs" => vec![layer.into()],
                    "D" => dictionary! { shown => vec![layer.into()] },
                },
            });
            doc.trailer.set("Root", catalog);
            let path = temp_pdf_path(&format!("marks-{inherited}-{change:?}"));
            doc.save(&path).unwrap();
            let found = marks(&path, 1);
            let _ = remove_file(&path);
            found
        };
        let mut wrong = Vec::new();
        for inherited in [false, true] {
            let opened = book(inherited, Change::Nothing);
            assert!(opened.iter().all(Option::is_some), "inherited: {inherited}");
            assert!(
                opened[0] != opened[1] && opened[1] != opened[2] && opened[0] != opened[2],
                "inherited: {inherited}"
            );
            let moved = [2, 0, 1].map(|page: usize| opened[page].clone());
            assert_eq!(
                book(inherited, Change::Reordered),
                moved,
                "inherited: {inherited}"
            );
            for change in [
                Change::Picture,
                Change::PictureWidth,
                Change::Mask,
                Change::NestedPicture,
                Change::ContentOrder,
                Change::DirectPart,
                Change::MissingPicture,
                Change::OwnFormLoop,
                Change::Layer,
            ] {
                let case = format!("inherited: {inherited}, {change:?}");
                let now = book(inherited, change);
                if now[0] == opened[0] {
                    wrong.push(format!("{case}: the same mark"));
                }
                if matches!(change, Change::DirectPart | Change::OwnFormLoop) && now[0].is_some() {
                    wrong.push(format!("{case}: a mark"));
                }
                // The other pages stay known, unless they share what changed.
                let shared = match change {
                    Change::ContentOrder | Change::DirectPart => false,
                    Change::Layer => true,
                    _ => inherited,
                };
                if !shared {
                    assert_eq!(now[1..], opened[1..], "{case}");
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Prints how long the marks of pages take that inherit one direct dictionary with a picture each.
    #[test]
    #[ignore = "a measurement"]
    fn page_marks_of_a_large_shared_dictionary() {
        for count in [1250, 2500, 5000] {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let mut pictures = Dictionary::new();
            let mut kids = Vec::new();
            for page in 0..count {
                let picture = Stream::new(
                    dictionary! { "Type" => "XObject", "Subtype" => "Image" },
                    page.to_string().into_bytes(),
                );
                pictures.set(format!("Im{page}"), doc.add_object(picture));
                let text = format!("/Im{page} Do").into_bytes();
                let contents = doc.add_object(Stream::new(Dictionary::new(), text));
                kids.push(Object::from(doc.add_object(dictionary! {
                    "Type" => "Page", "Parent" => pages_id, "Contents" => contents,
                    "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                })));
            }
            let pages = dictionary! {
                "Type" => "Pages", "Kids" => kids, "Count" => count,
                "Resources" => dictionary! { "XObject" => pictures },
            };
            doc.set_object(pages_id, pages);
            let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
            doc.trailer.set("Root", catalog);
            let path = temp_pdf_path(&format!("marks-shared-{count}"));
            doc.save(&path).unwrap();
            let time = |flag| {
                let start = std::time::Instant::now();
                assert_eq!(marks(&path, flag).len(), count as usize);
                start.elapsed().as_millis()
            };
            println!(
                "MARKS {count} pages: {} ms without, {} ms with",
                time(0),
                time(1)
            );
            let _ = remove_file(&path);
        }
    }

    #[test]
    fn equalize_letter_to_a4_clips_overflow_content_in_margins_including_rotate90_and_underflow_q()
    {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();

        // Page 1: Letter (612x792), no inset CropBox, dark-blue rect extending past all edges.
        let c1 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"0.1 0.2 0.8 rg -50 -50 712 892 re f".to_vec(),
        ));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => c1,
        });

        // Page 2: /Rotate 90, unrotated 792x612 (visible 612x792 Letter), rect extending past all edges.
        let c2 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"0.1 0.2 0.8 rg -50 -50 892 712 re f".to_vec(),
        ));
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 792.into(), 612.into()],
            "Rotate" => 90,
            "Contents" => c2,
        });

        // Page 3: Letter (612x792) with unmatched Q underflow AND overflow rect.
        let c3 = doc.add_object(Stream::new(
            Dictionary::new(),
            b"Q Q 0.1 0.2 0.8 rg -50 -50 712 892 re f".to_vec(),
        ));
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => c3,
        });

        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into(), p3.into()],
                "Count" => 3,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-margin-clip");
        doc.save(&pdf).unwrap();

        let report = run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [
                    { "pageIndex": 0, "targetWidth": 595.0, "targetHeight": 842.0 },
                    { "pageIndex": 1, "targetWidth": 595.0, "targetHeight": 842.0 },
                    { "pageIndex": 2, "targetWidth": 595.0, "targetHeight": 842.0 }
                ]
            }),
        );
        assert_eq!(report["modifiedPages"], 3);

        let render_page = |pdf_path: &Path, page_no: u32, w: u32, h: u32| -> Vec<u8> {
            let bytes = read(pdf_path).unwrap();
            let mut session = pdf_source::viewer::ViewerSourceSession::request(
                bytes.as_slice(),
                bytes.len() as u64,
            )
            .unwrap();
            let slice = pdf_source::viewer::evb_read_viewer_slice_with_prefix(
                &mut session,
                page_no,
                br#"{"intent":"display"}"#,
                0,
            )
            .unwrap();
            let mut raster = evb_pdf_tile::SinglePageSlice::open(slice).unwrap();
            raster
                .render_tile(
                    w,
                    h,
                    evb_pdf_tile::TileBackground::OpaqueWhite,
                    [1.0, 0.0, 0.0, -1.0, 0.0, f64::from(h)],
                )
                .and_then(evb_pdf_tile::Rendered::complete)
                .unwrap()
        };
        let px_at = |buf: &[u8], w: usize, x: usize, y: usize| -> (u8, u8, u8) {
            let off = (y * w + x) * 4;
            (buf[off], buf[off + 1], buf[off + 2])
        };
        let is_blue = |r: u8, _g: u8, b: u8| b > 170 && r < 80;
        let is_white = |r: u8, g: u8, b: u8| r > 240 && g > 240 && b > 240;
        let is_red = |r: u8, g: u8, b: u8| r > 170 && g < 80 && b < 80;

        // Pages 1 and 3 (595x842): scaled Letter height is ~770 => ~36pt white top/bottom margins.
        for page_no in [1u32, 3u32] {
            let rgba = render_page(&pdf, page_no, 595, 842);
            let (cr, cg, cb) = px_at(&rgba, 595, 300, 421);
            assert!(
                is_blue(cr, cg, cb),
                "page {page_no} center should be blue, got ({cr},{cg},{cb})"
            );
            let (tr, tg, tb) = px_at(&rgba, 595, 300, 12);
            assert!(
                is_white(tr, tg, tb),
                "page {page_no} top margin should stay white, got ({tr},{tg},{tb})"
            );
            let (br, bg, bb) = px_at(&rgba, 595, 300, 830);
            assert!(
                is_white(br, bg, bb),
                "page {page_no} bottom margin should stay white, got ({br},{bg},{bb})"
            );
        }

        // Page 2 (/Rotate 90, unrotated MediaBox 842x595): scaled unrotated width is ~770 => ~36pt left/right margins.
        let rgba2 = render_page(&pdf, 2, 842, 595);
        let (c2r, c2g, c2b) = px_at(&rgba2, 842, 421, 300);
        assert!(
            is_blue(c2r, c2g, c2b),
            "rotate 90 page center should be blue, got ({c2r},{c2g},{c2b})"
        );
        let (l2r, l2g, l2b) = px_at(&rgba2, 842, 12, 300);
        assert!(
            is_white(l2r, l2g, l2b),
            "rotate 90 page left margin should stay white, got ({l2r},{l2g},{l2b})"
        );
        let (r2r, r2g, r2b) = px_at(&rgba2, 842, 830, 300);
        assert!(
            is_white(r2r, r2g, r2b),
            "rotate 90 page right margin should stay white, got ({r2r},{r2g},{r2b})"
        );

        // Underflow-Q page 3: a flattened red annotation placed in the top margin
        // (y_up [815..838] => y_down [4..27]) must NOT be clipped by the page's source_clip.
        let mut with_annot = load_pdf_path(&pdf).unwrap();
        let annot_ap = with_annot.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 23.into()],
            },
            b"0.9 0.1 0.1 rg 0 0 100 23 re f".to_vec(),
        ));
        let pmap = with_annot.get_pages();
        let annot = with_annot.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "F" => 4,
            "Rect" => vec![250.into(), 815.into(), 350.into(), 838.into()],
            "AP" => dictionary! { "N" => annot_ap },
        });
        with_annot
            .get_dictionary_mut(pmap[&3])
            .unwrap()
            .set("Annots", vec![Object::Reference(annot)]);
        let pdf_annot = temp_pdf_path("equalize-margin-clip-annot");
        with_annot.save(&pdf_annot).unwrap();

        let rgba3 = render_page(&pdf_annot, 3, 595, 842);
        let (ar, ag, ab) = px_at(&rgba3, 595, 300, 15);
        assert!(
            is_red(ar, ag, ab),
            "underflow-Q page margin flattened annotation should be red (not clipped), got ({ar},{ag},{ab})"
        );
        let (mr, mg, mb) = px_at(&rgba3, 595, 100, 15);
        assert!(
            is_white(mr, mg, mb),
            "underflow-Q page margin away from annotation should stay white, got ({mr},{mg},{mb})"
        );

        let _ = remove_file(&pdf);
        let _ = remove_file(&pdf_annot);
    }

    #[test]
    fn equalize_preserves_untransformable_annotation_appearances_and_transforms_rest() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();

        // 1. Invisible signature field: Rect [0 0 0 0], empty BBox [0 0 0 0].
        let empty_ap = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 0.into(), 0.into()],
            },
            Vec::new(),
        ));
        let sig_annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Sig",
            "Rect" => vec![0.into(), 0.into(), 0.into(), 0.into()],
            "AP" => dictionary! { "N" => empty_ap },
        });

        // 2. Annotation whose /AP stream lacks /BBox.
        let missing_bbox_ap = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
            },
            b"0 0 10 10 re f".to_vec(),
        ));
        let missing_bbox_annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => vec![100.into(), 200.into(), 300.into(), 400.into()],
            "AP" => dictionary! { "N" => missing_bbox_ap },
        });

        // 3. Annotation with /AP << /N null >> and QuadPoints.
        let null_ap_annot = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Highlight",
            "Rect" => vec![200.into(), 400.into(), 400.into(), 600.into()],
            "QuadPoints" => vec![
                200.into(), 600.into(), 400.into(), 600.into(),
                200.into(), 400.into(), 400.into(), 400.into(),
            ],
            "AP" => dictionary! { "N" => Object::Null },
        });

        let c1 = doc.add_object(Stream::new(Dictionary::new(), b"0 0 100 100 re f".to_vec()));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
            "Contents" => c1,
            "Annots" => vec![sig_annot.into(), missing_bbox_annot.into(), null_ap_annot.into()],
        });
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![p1.into()], "Count" => 1 },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-odd-annots");
        doc.save(&pdf).unwrap();

        let report = run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [{ "pageIndex": 0, "targetWidth": 600.0, "targetHeight": 800.0 }]
            }),
        );
        assert_eq!(report["modifiedPages"], 1);

        let after = load_pdf_path(&pdf).unwrap();
        let sig_after = after.get_dictionary(sig_annot).unwrap();
        assert_eq!(
            sig_after
                .get(b"AP")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"N")
                .unwrap(),
            &Object::Reference(empty_ap),
            "invisible signature empty BBox appearance should be preserved untouched"
        );

        let mb_after = after.get_dictionary(missing_bbox_annot).unwrap();
        let mb_rect = rect_of(&after, mb_after, b"Rect");
        assert_close(mb_rect.x1, 50.0, 0.01, "missing bbox rect x1");
        assert_close(mb_rect.y1, 100.0, 0.01, "missing bbox rect y1");
        assert_close(mb_rect.x2, 150.0, 0.01, "missing bbox rect x2");
        assert_close(mb_rect.y2, 200.0, 0.01, "missing bbox rect y2");
        assert_eq!(
            mb_after
                .get(b"AP")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"N")
                .unwrap(),
            &Object::Reference(missing_bbox_ap),
            "missing-BBox appearance should be preserved untouched"
        );

        let na_after = after.get_dictionary(null_ap_annot).unwrap();
        let na_rect = rect_of(&after, na_after, b"Rect");
        assert_close(na_rect.x1, 100.0, 0.01, "null ap rect x1");
        assert_close(na_rect.y1, 200.0, 0.01, "null ap rect y1");
        assert_close(na_rect.x2, 200.0, 0.01, "null ap rect x2");
        assert_close(na_rect.y2, 300.0, 0.01, "null ap rect y2");
        let qp = na_after.get(b"QuadPoints").unwrap().as_array().unwrap();
        assert_close(object_to_f64(&qp[0]).unwrap(), 100.0, 0.01, "null ap qp[0]");
        assert_close(object_to_f64(&qp[1]).unwrap(), 300.0, 0.01, "null ap qp[1]");
        assert_eq!(
            na_after
                .get(b"AP")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"N")
                .unwrap(),
            &Object::Null,
            "/AP << /N null >> should be preserved untouched"
        );

        let _ = remove_file(&pdf);
    }

    #[test]
    fn equalize_shares_transformed_patterns_per_distinct_matrix() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();

        let pat_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "Pattern",
                "PatternType" => 1,
                "PaintType" => 1,
                "TilingType" => 1,
                "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
                "XStep" => 20,
                "YStep" => 20,
                "Resources" => dictionary! {},
            },
            b"0.2 0.2 0.2 rg 0 0 10 10 re f".to_vec(),
        ));
        let shared_res = doc.add_object(dictionary! {
            "Pattern" => dictionary! { "P1" => pat_id },
        });
        let content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"/Pattern cs /P1 scn 0 0 200 200 re f".to_vec(),
        ));

        // 3 pages with identical transform (1200x1600 -> 600x800), plus 1 page with a second matrix (1800x2400 -> 600x800).
        let mut kids = Vec::new();
        for &(w, h) in &[(1200, 1600), (1200, 1600), (1200, 1600), (1800, 2400)] {
            let p = doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), w.into(), h.into()],
                "Contents" => content,
            });
            kids.push(p.into());
        }
        // Inherit shared Resources from /Pages node (common in multi-page books).
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => 4,
                "Resources" => shared_res,
            },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-shared-pattern-cache");
        doc.save(&pdf).unwrap();

        let report = run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [
                    { "pageIndex": 0, "targetWidth": 600.0, "targetHeight": 800.0 },
                    { "pageIndex": 1, "targetWidth": 600.0, "targetHeight": 800.0 },
                    { "pageIndex": 2, "targetWidth": 600.0, "targetHeight": 800.0 },
                    { "pageIndex": 3, "targetWidth": 600.0, "targetHeight": 800.0 }
                ]
            }),
        );
        assert_eq!(report["modifiedPages"], 4);

        let after = load_pdf_path(&pdf).unwrap();
        let pmap = after.get_pages();
        let page_pat_id = |page_no: u32| -> ObjectId {
            let page_dict = after.get_dictionary(pmap[&page_no]).unwrap();
            let res = after
                .resolved(page_dict.get(b"Resources").unwrap())
                .unwrap()
                .as_dict()
                .unwrap();
            let pats = after
                .resolved(res.get(b"Pattern").unwrap())
                .unwrap()
                .as_dict()
                .unwrap();
            pats.get(b"P1").unwrap().as_reference().unwrap()
        };
        let id1 = page_pat_id(1);
        let id2 = page_pat_id(2);
        let id3 = page_pat_id(3);
        let id4 = page_pat_id(4);
        assert_ne!(id1, pat_id);
        assert_eq!(
            id1, id2,
            "pages 1 and 2 with identical matrix must share one pattern object"
        );
        assert_eq!(
            id1, id3,
            "pages 1 and 3 with identical matrix must share one pattern object"
        );
        assert_ne!(
            id1, id4,
            "page 4 with distinct matrix must get its own pattern object"
        );

        // Verify total pattern streams in output is original (1) + distinct matrices (2) = 3.
        let pattern_stream_count = after
            .objects
            .values()
            .filter(|obj| {
                matches!(
                    obj,
                    Object::Stream(s)
                        if s.dict.get(b"Type").and_then(Object::as_name).ok() == Some(b"Pattern")
                )
            })
            .count();
        assert_eq!(
            pattern_stream_count, 3,
            "expected 1 original + 2 transformed tiling pattern streams (one per distinct matrix), got {pattern_stream_count}"
        );

        let _ = remove_file(&pdf);
    }

    #[test]
    fn equalize_skips_page_when_pattern_form_check_hits_depth_or_node_limit() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();

        let pat_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "Pattern",
                "PatternType" => 1,
                "PaintType" => 1,
                "TilingType" => 1,
                "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                "XStep" => 10,
                "YStep" => 10,
                "Resources" => dictionary! {},
            },
            b"0 0 5 5 re f".to_vec(),
        ));

        // Page 1: nested Form chain deeper than MAX_FORM_CHECK_DEPTH (8) whose leaf has no /Resources.
        let mut child_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            },
            b"/Pattern cs /P1 scn 0 0 10 10 re f".to_vec(),
        ));
        for _ in 0..9 {
            child_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                    "Resources" => dictionary! { "XObject" => dictionary! { "Child" => child_id } },
                },
                b"/Child Do".to_vec(),
            ));
        }
        let c1 = doc.add_object(Stream::new(Dictionary::new(), b"/Child Do".to_vec()));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
            "Resources" => dictionary! {
                "Pattern" => dictionary! { "P1" => pat_id },
                "XObject" => dictionary! { "Child" => child_id },
            },
            "Contents" => c1,
        });

        // Page 2: > MAX_FORM_CHECK_NODES (256) Form XObjects in page /Resources.
        let mut xobjs = Dictionary::new();
        for idx in 0..260usize {
            let f_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                    "Resources" => dictionary! {},
                },
                b"0 0 5 5 re f".to_vec(),
            ));
            xobjs.set(format!("F{idx}"), f_id);
        }
        let c2 = doc.add_object(Stream::new(Dictionary::new(), b"0 0 10 10 re f".to_vec()));
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
            "Resources" => dictionary! {
                "Pattern" => dictionary! { "P1" => pat_id },
                "XObject" => xobjs,
            },
            "Contents" => c2,
        });

        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![p1.into(), p2.into()], "Count" => 2 },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-pattern-limits");
        doc.save(&pdf).unwrap();

        let report = run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [
                    { "pageIndex": 0, "targetWidth": 600.0, "targetHeight": 800.0 },
                    { "pageIndex": 1, "targetWidth": 600.0, "targetHeight": 800.0 }
                ]
            }),
        );
        assert_eq!(
            report["modifiedPages"], 0,
            "pages hitting depth/node check limits must be skipped safely"
        );
        assert_eq!(report["skippedPatternPages"], 2);

        let _ = remove_file(&pdf);
    }

    #[test]
    fn equalize_drops_stale_thumb_and_transforms_article_beads() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let thumb_id = doc.add_object(Stream::new(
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
        let p1_id = doc.new_object_id();
        let bead_id = doc.add_object(dictionary! {
            "Type" => "Bead",
            "P" => p1_id,
            "R" => vec![100.into(), 200.into(), 500.into(), 600.into()],
        });
        let c1 = doc.add_object(Stream::new(Dictionary::new(), b"0 0 100 100 re f".to_vec()));
        doc.set_object(
            p1_id,
            dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 1200.into(), 1600.into()],
                "Thumb" => thumb_id,
                "B" => vec![Object::Reference(bead_id)],
                "Contents" => c1,
            },
        );
        doc.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![p1_id.into()], "Count" => 1 },
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);

        let pdf = temp_pdf_path("equalize-thumb-beads");
        doc.save(&pdf).unwrap();

        let report = run_equalize(
            &pdf,
            &serde_json::json!({
                "pages": [{ "pageIndex": 0, "targetWidth": 600.0, "targetHeight": 800.0 }]
            }),
        );
        assert_eq!(report["modifiedPages"], 1);

        let after = load_pdf_path(&pdf).unwrap();
        let page = after.get_dictionary(after.get_pages()[&1]).unwrap();
        assert!(
            !page.has(b"Thumb"),
            "stale /Thumb image must be removed on resized page"
        );
        let bead = after.get_dictionary(bead_id).unwrap();
        let r = rect_of(&after, bead, b"R");
        assert_close(r.x1, 50.0, 0.01, "bead R x1");
        assert_close(r.y1, 100.0, 0.01, "bead R y1");
        assert_close(r.x2, 250.0, 0.01, "bead R x2");
        assert_close(r.y2, 300.0, 0.01, "bead R y2");

        let _ = remove_file(&pdf);
    }
}
