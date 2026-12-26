use super::*;

#[test]
fn text_on_a_page_without_scans_is_painted_without_waiting_for_a_cover() {
    let mut scan = PageTextScan::default();
    let first = Content::decode_strict(b"BT (a) Tj (b) Tj ET").unwrap();
    let second = Content::decode_strict(b"/Im0 Do BT 2 Tr (c) Tj ET").unwrap();
    assert!(scan
        .scan_stream(&first.operations, |_, _, _, _, _| false)
        .is_empty());
    assert!(scan
        .scan_stream(&second.operations, |_, _, _, _, _| false)
        .is_empty());
    assert!(scan.painted && !scan.hidden && scan.unsupported.is_none());
    // No later scan can cover the text, so none of it waits for one.
    assert!(scan.uncovered.is_empty());
}

#[test]
fn scan_stream_validates_tr_operands_earlier_stream_cover_inline_images_and_quote_state() {
    // Fractional and out-of-range Tr values are refused as malformed and never become mode 3.
    for stream_bytes in [
        b"BT /F1 12 Tf 3.5 Tr (old) Tj ET".as_slice(),
        b"BT /F1 12 Tf 8 Tr (old) Tj ET".as_slice(),
    ] {
        let mut scan = PageTextScan::default();
        let content = Content::decode_strict(stream_bytes).unwrap();
        let hidden = scan.scan_stream(&content.operations, |_, _, _, _, _| false);
        assert!(hidden.is_empty());
        assert!(scan.painted && !scan.hidden);
        assert_eq!(scan.unsupported, Some("a Tr operator is malformed"));
    }

    // Malformed 3-operand `re` does not panic and leaves clip unset.
    let mut bad_re = PageTextScan::default();
    let bad_re_ops = Content::decode_strict(b"0 0 100 re W n").unwrap();
    assert!(bad_re
        .scan_stream(&bad_re_ops.operations, |_, _, _, _, _| false)
        .is_empty());
    assert!(bad_re.clip.is_none());

    // An opaque cover in a later content stream refuses replacement of text from an earlier stream.
    let mut multi = PageTextScan::with_cover(true);
    let s0 = Content::decode_strict(b"BT /F1 12 Tf (old) Tj ET").unwrap();
    let s1 = Content::decode_strict(b"/Im0 Do").unwrap();
    assert!(multi
        .scan_stream(&s0.operations, |_, _, _, _, _| false)
        .is_empty());
    assert!(multi
        .scan_stream(&s1.operations, |_, _, _, _, _| true)
        .is_empty());
    assert_eq!(
        multi.unsupported,
        Some("an opaque scan covers text an earlier content stream shows")
    );

    // An inline image with no hidden text must not trigger the inline-image refusal.
    let mut bi_scan = PageTextScan::default();
    let bi_ops = vec![
        ContentOperation::new("BI", Vec::new()),
        ContentOperation::new("EI", Vec::new()),
    ];
    assert!(bi_scan
        .scan_stream(&bi_ops, |_, _, _, _, _| false)
        .is_empty());
    assert_eq!(bi_scan.unsupported, None);

    // Decoded unfiltered inline images (e.g., Acrobat Paper Capture 1x1 erase masks)
    // sharing a stream with hidden `3 Tr` text round-trip through `Content::encode`
    // and must remain replaceable, while undecoded/filtered inline images stay refused.
    let decoded_bi_stream =
        b"q 10 0 0 10 0 0 cm BI\n/W 1\n/H 1\n/IM true\n/BPC 1\nID\n\x00\nEI Q BT /F1 12 Tf 3 Tr (old) Tj ET";
    let decoded_bi = Content::decode_strict(decoded_bi_stream).unwrap();
    let mut decoded_bi_scan = PageTextScan::default();
    let decoded_hidden = decoded_bi_scan.scan_stream(&decoded_bi.operations, |_, _, _, _, _| false);
    assert_eq!(decoded_hidden.len(), 1);
    assert!(decoded_bi_scan.hidden && !decoded_bi_scan.painted);
    assert_eq!(decoded_bi_scan.unsupported, None);
    let stripped_ops: Vec<_> = decoded_bi
        .operations
        .into_iter()
        .enumerate()
        .filter(|(index, _)| decoded_hidden.binary_search(index).is_err())
        .map(|(_, op)| op)
        .collect();
    let reencoded = Content {
        operations: stripped_ops,
    }
    .encode()
    .unwrap();
    let reparsed = Content::decode_strict(&reencoded).unwrap();
    assert!(reparsed.operations.iter().any(|op| {
        op.operator == "BI"
            && matches!(
                op.operands.as_slice(),
                [Object::Stream(stream)] if stream.content == b"\x00"
            )
    }));
    assert!(reparsed
        .operations
        .iter()
        .all(|op| !is_text_show(&op.operator)));

    let filtered_bi_stream =
        b"q BI /W 1 /H 1 /BPC 8 /CS /G /F /AHx ID 00> EI Q BT /F1 12 Tf 3 Tr (old) Tj ET";
    let filtered_bi = parse_content(filtered_bi_stream).unwrap().unwrap();
    let mut filtered_bi_scan = PageTextScan::default();
    let filtered_hidden =
        filtered_bi_scan.scan_stream(&filtered_bi.operations, |_, _, _, _, _| false);
    assert_eq!(filtered_hidden.len(), 1);
    assert_eq!(
        filtered_bi_scan.unsupported,
        Some("hidden text shares a content stream with an inline image")
    );

    // Removing a hidden `"` operator preserves Tw and Tc; removing `Tj` leaves no spacing ops.
    let quote_left = state_left_by_show(ContentOperation::new(
        "\"",
        vec![1.into(), 2.into(), Object::string_literal("old")],
    ));
    assert_eq!(quote_left.len(), 2);
    assert_eq!(quote_left[0].operator, "Tw");
    assert_eq!(quote_left[1].operator, "Tc");
    assert!(state_left_by_show(ContentOperation::new(
        "Tj",
        vec![Object::string_literal("old")],
    ))
    .is_empty());

    // A stream containing an unrecognized compatibility operator (`BX @ EX`)
    // causes lopdf's permissive decoder to stop early before trailing drawing
    // commands; completeness must be false so rewriting refuses instead of
    // truncating visible page content.
    let truncated_stream =
        b"q BI /W 1 /H 1 /IM true /BPC 1 ID \x00 EI Q BT /F1 12 Tf 3 Tr (old) Tj ET BX @ EX 1 0 0 rg 0 0 20 20 re f";
    let (_, complete_truncated) = parse_content_with_completeness(truncated_stream)
        .unwrap()
        .unwrap();
    assert!(!complete_truncated);
    // Even when `1 0 R` sequences inside `BX ... EX` happen to match the
    // trailing operator count, exact operator-name comparison still detects
    // lopdf's early stop.
    let same_count_truncated =
        b"BT /F1 12 Tf 3 Tr (old) Tj ET BX 1 0 R 1 0 R 1 0 R 1 0 R 1 0 R @ EX 1 0 0 rg 0 0 20 20 re f";
    let (_, complete_same_count) = parse_content_with_completeness(same_count_truncated)
        .unwrap()
        .unwrap();
    assert!(!complete_same_count);
    let (_, complete_valid) = parse_content_with_completeness(decoded_bi_stream)
        .unwrap()
        .unwrap();
    assert!(complete_valid);
    // An unfiltered inline image whose pixel byte is 0x20 (space) must still
    // be recognized as completely decoded by `Content::decode_strict`.
    let space_pixel_bi_stream =
        b"q BI /W 1 /H 1 /IM true /BPC 1 ID \x20 EI Q BT /F1 12 Tf 3 Tr (old) Tj ET";
    let (_, complete_space_pixel) = parse_content_with_completeness(space_pixel_bi_stream)
        .unwrap()
        .unwrap();
    assert!(complete_space_pixel);
}

#[test]
fn strip_evb_only_preserves_foreign_hidden_text_in_both_stream_orders() {
    let build_mixed_pdf = |evb_first: bool| {
        let mut doc = Document::with_version("1.4");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let evb_bytes = [
            EVB_OCR_LAYER_BEGIN,
            b"q BT 3 Tr /EVBOcr_f0 12 Tf (OLD_EVB) Tj ET Q",
            EVB_OCR_LAYER_END,
        ]
        .concat();
        let evb_stream = doc.add_object(Stream::new(Dictionary::new(), evb_bytes));
        let foreign_stream = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q BT 3 Tr /F1 12 Tf (FOREIGN_KEPT) Tj ET Q".to_vec(),
        ));
        let order = if evb_first {
            vec![
                Object::Reference(evb_stream),
                Object::Reference(foreign_stream),
            ]
        } else {
            vec![
                Object::Reference(foreign_stream),
                Object::Reference(evb_stream),
            ]
        };
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 250.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font_id },
            },
            "Contents" => Object::Array(order),
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    };

    let run_strip = |pdf: &[u8], mode: StripHiddenText| -> (String, StrippedOcrText) {
        let mut source = SourcePdf::open_append_base(pdf, pdf.len() as u64).unwrap();
        let mut incremental = source.take_append_base().unwrap();
        let page_id = PageTreeResolver::new(&incremental.previous_document)
            .unwrap()
            .page_id(&incremental.previous_document, 1)
            .unwrap();
        prepare_incremental_overlay_page(&mut incremental, page_id).unwrap();
        let structural = Some(&source as StructuralSource);
        let stripped =
            strip_previous_ocr_text(&mut incremental, structural, page_id, mode).unwrap();
        let combined = incremental
            .new_document
            .get_page_contents(page_id)
            .into_iter()
            .map(|id| {
                let bytes = read_content_stream(&incremental, structural, id)
                    .unwrap()
                    .unwrap();
                String::from_utf8_lossy(&bytes).into_owned()
            })
            .collect::<Vec<_>>()
            .join("\n");
        (combined, stripped)
    };

    for evb_first in [true, false] {
        let pdf = build_mixed_pdf(evb_first);

        // Replace only EVB OCR: EVB stream removed, foreign hidden stream and its font kept.
        let (after_evb_only, stripped_evb_only) = run_strip(&pdf, StripHiddenText::EvbOnly);
        assert!(
            !after_evb_only.contains("OLD_EVB"),
            "evb_first={evb_first}: {after_evb_only}"
        );
        assert!(
            after_evb_only.contains("FOREIGN_KEPT"),
            "evb_first={evb_first}: {after_evb_only}"
        );
        assert!(stripped_evb_only
            .kept_fonts
            .as_ref()
            .is_some_and(|fonts| fonts.contains(b"F1".as_slice())));

        // Replace All: both EVB and foreign hidden show operators removed.
        let (after_all, _) = run_strip(&pdf, StripHiddenText::All);
        assert!(
            !after_all.contains("OLD_EVB"),
            "evb_first={evb_first}: {after_all}"
        );
        assert!(
            !after_all.contains("FOREIGN_KEPT"),
            "evb_first={evb_first}: {after_all}"
        );

        // Fill missing text (EvbOnlyIfPresent) on a mixed page: EVB removed, foreign kept in both orders.
        let (after_missing_mixed, stripped_missing) =
            run_strip(&pdf, StripHiddenText::EvbOnlyIfPresent);
        assert!(
            !after_missing_mixed.contains("OLD_EVB"),
            "evb_first={evb_first}: {after_missing_mixed}"
        );
        assert!(
            after_missing_mixed.contains("FOREIGN_KEPT"),
            "evb_first={evb_first}: {after_missing_mixed}"
        );
        assert!(stripped_missing
            .kept_fonts
            .as_ref()
            .is_some_and(|fonts| fonts.contains(b"F1".as_slice())));
    }

    // Fill missing text (EvbOnlyIfPresent) on a foreign-only page (no EVB stream): strips foreign hidden text.
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let foreign_stream = doc.add_object(Stream::new(
        Dictionary::new(),
        b"q BT 3 Tr /F1 12 Tf (BROKEN_FOREIGN) Tj ET Q".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 400.into(), 250.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        "Contents" => Object::Reference(foreign_stream),
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut foreign_only_pdf = Vec::new();
    doc.save_to(&mut foreign_only_pdf).unwrap();
    let (after_foreign_only, _) = run_strip(&foreign_only_pdf, StripHiddenText::EvbOnlyIfPresent);
    assert!(
        !after_foreign_only.contains("BROKEN_FOREIGN"),
        "{after_foreign_only}"
    );
}

/// One such page used to stop the OCR of the whole document.
#[test]
fn a_page_whose_annotation_list_is_null_or_missing_takes_new_text() {
    for dangling in [false, true] {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let missing = doc.new_object_id();
        let list = if dangling {
            Object::Reference(missing)
        } else {
            Object::Null
        };
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 250.into()],
            "Annots" => list,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let mut source = SourcePdf::open_append_base(&bytes[..], bytes.len() as u64).unwrap();
        let mut incremental = source.take_append_base().unwrap();
        prepare_incremental_overlay_page(&mut incremental, page_id).unwrap();
        let page = incremental.new_document.get_dictionary(page_id).unwrap();
        assert!(!page.has(b"Annots"), "dangling: {dangling}");
    }
}

#[test]
fn non_rect_clip_paths_bound_image_coverage_accurately() {
    let build_clipped_image_pdf = |clip_ops: &[u8]| -> Vec<u8> {
        let mut doc = Document::with_version("1.4");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 200,
                "Height" => 100,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0xffu8; 200 * 100],
        ));
        let mut stream = Vec::new();
        stream.extend_from_slice(b"BT /F1 12 Tf 1 0 0 1 20 120 Tm (Born digital text) Tj ET\n");
        stream.extend_from_slice(b"q ");
        stream.extend_from_slice(clip_ops);
        stream.extend_from_slice(b" 300 0 0 150 0 0 cm /Im0 Do Q\n");
        let content_id = doc.add_object(Stream::new(Dictionary::new(), stream));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 150.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font_id },
                "XObject" => dictionary! { "Im0" => image_id },
            },
            "Contents" => Object::Reference(content_id),
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    };

    let measure_coverage = |clip_ops: &[u8]| -> f64 {
        let pdf = build_clipped_image_pdf(clip_ops);
        let json = crate::ocr_layer::ocr_text_visibility_from_source(
            pdf.as_slice(),
            pdf.len() as u64,
            &[1],
            false,
        )
        .unwrap();
        let report: crate::ocr_layer::visibility::OcrTextVisibilityReport =
            serde_json::from_slice(&json).unwrap();
        assert!(report.pages[0].painted_text);
        report.pages[0].image_coverage
    };

    // 30x20 corner on a 300x150 page = 600 / 45000 = 0.0133.
    // Before R11.3 fix, every non-`re` path below reported 1.0000 coverage.
    for (label, clip_ops, expected) in [
        ("re control", b"10 10 30 20 re W n".as_slice(), 0.0133),
        (
            "m/l polygon rectangle",
            b"10 10 m 40 10 l 40 30 l 10 30 l h W n".as_slice(),
            0.0133,
        ),
        (
            "even-odd triangle",
            b"10 10 m 40 10 l 25 30 l h W* n".as_slice(),
            0.0133,
        ),
        (
            "cubic bezier c",
            b"10 10 m 40 10 40 30 10 30 c h W n".as_slice(),
            0.0133,
        ),
        (
            "cubic bezier v and y",
            b"10 10 m 40 10 40 30 v 10 30 10 10 y h W n".as_slice(),
            0.0133,
        ),
        (
            "compound two-subpath re clip",
            b"10 10 15 20 re 25 10 15 20 re W n".as_slice(),
            0.0133,
        ),
        (
            "rotated cm before m/l clip",
            b"0 1 -1 0 40 10 cm 0 0 m 20 0 l 20 30 l 0 30 l h W n 0 -1 1 0 -10 40 cm".as_slice(),
            0.0133,
        ),
        (
            "full-page polygon positive control",
            b"0 0 m 300 0 l 300 150 l 0 150 l h W n".as_slice(),
            1.0,
        ),
        (
            "malformed m operand stays unbounded",
            b"10 m W n".as_slice(),
            1.0,
        ),
        (
            "line without moveto stays unbounded",
            b"10 10 l 40 30 l W n".as_slice(),
            1.0,
        ),
        ("empty clip stays unbounded", b"W n".as_slice(), 1.0),
    ] {
        assert_eq!(
            measure_coverage(clip_ops),
            expected,
            "{label}: image_coverage"
        );
    }
}
