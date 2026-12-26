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

#[test]
fn overlay_accepts_null_but_refuses_a_dangling_annotation_list() {
    for dangling in [false, true] {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 250.into()],
            "Annots" => Object::Null,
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
        if dangling {
            // Inject the broken reference at the overlay boundary. A free
            // xref slot may already have been normalized to null on open.
            incremental
                .previous_document
                .get_dictionary_mut(page_id)
                .unwrap()
                .set("Annots", Object::Reference((998, 0)));
        }
        let result = prepare_incremental_overlay_page(&mut incremental, page_id);
        if dangling {
            assert!(result.is_err());
            assert!(!incremental.new_document.objects.contains_key(&page_id));
        } else {
            result.unwrap();
            let page = incremental.new_document.get_dictionary(page_id).unwrap();
            assert!(page.get(b"Annots").unwrap().as_array().unwrap().is_empty());
        }
    }
}

#[test]
fn streaming_content_scan_matches_buffered_parse_across_edge_cases() {
    let mut large_paths = Vec::with_capacity(50_000 * 14 + 64);
    large_paths.extend_from_slice(b"q ");
    for i in 0..50_000u32 {
        large_paths.extend_from_slice(b"0 0 m 10 10 l S ");
        if i == 25_000 {
            large_paths.extend_from_slice(b"BT /F1 12 Tf 3 Tr (hidden) Tj ET ");
        }
    }
    large_paths.extend_from_slice(b"Q");

    let cases: &[&[u8]] = &[
        b"",
        b"   % comment without trailing newline",
        b"BT /F1 12 Tf (visible) Tj ET",
        b"BT /F1 12 Tf 3 Tr (hidden) Tj ET % trailing comment",
        b"BT /F1 12 Tf 3 Tr (hidden) Tj ET % trailing comment\n",
        b"BT /F1 12 Tf (a) Tj ET 1 2",
        b"BT /F1 12 Tf 3 Tr (old) Tj ET BX 1 0 R 1 0 R 1 0 R 1 0 R 1 0 R @ EX 1 0 0 rg 0 0 20 20 re f",
        b"q BI /W 1 /H 1 /IM true /BPC 1 ID \x00 EI Q BT /F1 12 Tf 3 Tr (old) Tj ET",
        b"q BI /W 1 /H 1 /BPC 8 /CS /G /F /AHx ID 00> EI Q BT /F1 12 Tf 3 Tr (old) Tj ET",
        b"BT /F1 12 Tf 3 Tr 1 2 (quoted) \" ET",
        b"BT /F1 12 Tf (literal sentinel) Tj EvbEndOfContent ET",
        &large_paths,
    ];

    for &raw in cases {
        let (expected_content, expected_complete) =
            parse_content_with_completeness(raw).unwrap().unwrap();
        let mut buffered_scan = PageTextScan::default();
        let expected_hidden =
            buffered_scan.scan_stream(&expected_content.operations, |_, _, _, _, _| false);

        let mut bytes = raw.to_vec();
        let mut streamed_ops = 0usize;
        let mut streamed_scan = PageTextScan::default();
        let (streamed_hidden, streamed_complete) = streamed_scan
            .scan_bytes(&mut bytes, |_| streamed_ops += 1, |_, _, _, _, _| false)
            .unwrap()
            .unwrap();

        assert_eq!(bytes, raw, "stream_content_operations must restore bytes");
        assert_eq!(streamed_ops, expected_content.operations.len());
        assert_eq!(streamed_complete, expected_complete);
        assert_eq!(streamed_hidden, expected_hidden);
        assert_eq!(streamed_scan.painted, buffered_scan.painted);
        assert_eq!(streamed_scan.hidden, buffered_scan.hidden);
        assert_eq!(streamed_scan.unsupported, buffered_scan.unsupported);
    }
}

#[test]
fn stream_content_operations_does_not_mutate_callbacks_on_deep_parse_failure() {
    let mut deep = b"BT /F1 12 Tf (visible) Tj ET /Im1 Do ".to_vec();
    deep.extend(std::iter::repeat_n(b'[', 55));
    // Literal string full of closing brackets must not reset nesting depth.
    deep.extend_from_slice(b"(]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]) ");
    deep.extend(std::iter::repeat_n(b'[', 55));
    deep.extend(std::iter::repeat_n(b']', 110));
    deep.extend_from_slice(b" TJ");

    let mut scan = PageTextScan::with_cover(true);
    let mut seed = b"BT /F1 12 Tf 3 Tr (seed) Tj ET".to_vec();
    let (seed_hidden, seed_complete) = scan
        .scan_bytes(&mut seed, |_| {}, |_, _, _, _, _| false)
        .unwrap()
        .unwrap();
    assert_eq!(seed_hidden, vec![3]);
    assert!(seed_complete);
    assert!(scan.hidden);
    assert!(!scan.painted);

    let mut bytes = deep.clone();
    let mut ops = 0usize;
    let mut draws = 0usize;
    let result = scan
        .scan_bytes(
            &mut bytes,
            |_| ops += 1,
            |_, _, _, _, _| {
                draws += 1;
                false
            },
        )
        .unwrap();
    assert!(result.is_none(), "expected hard nesting parse failure");
    assert_eq!(bytes, deep, "input buffer must be restored");
    assert_eq!(ops, 0, "failing stream must not emit ops before failure");
    assert_eq!(draws, 0, "failing stream must not emit Do before failure");
    assert!(scan.hidden);
    assert!(!scan.painted);
    assert_eq!(scan.mode, 3);
}

#[test]
fn stream_content_operations_reserves_exact_sentinel_space() {
    let mut bytes = vec![b' '; 65_536];
    bytes.shrink_to_fit();
    let original_len = bytes.len();
    assert_eq!(bytes.capacity(), original_len);

    let result = stream_content_operations(&mut bytes, |_| true).unwrap();
    assert_eq!(result, Some(true));
    assert_eq!(bytes.len(), original_len);
    assert!(
        bytes.capacity() < original_len + 4096,
        "expected reserve_exact without doubling buffer, got capacity {} for len {}",
        bytes.capacity(),
        original_len
    );
}

#[test]
fn repeated_small_streams_with_xobject_and_incomplete_sibling_refuses_page() {
    let mut small_stream = Vec::with_capacity(128 * 14 + 32);
    small_stream.extend_from_slice(b"BT /F1 12 Tf ");
    for _ in 0..128 {
        small_stream.extend_from_slice(b"(a) Tj ");
    }
    small_stream.extend_from_slice(b"ET");

    let mut deep_fail = b"BT /F1 12 Tf (x) Tj ET ".to_vec();
    deep_fail.extend(std::iter::repeat_n(b'[', 105));
    deep_fail.extend(std::iter::repeat_n(b']', 105));
    deep_fail.extend_from_slice(b" TJ");

    let build_page = |streams: Vec<Vec<u8>>, repeats_of_first: usize| -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0xff],
        ));
        let mut content_refs = Vec::new();
        for (idx, payload) in streams.into_iter().enumerate() {
            let sid = doc.add_object(Stream::new(dictionary! {}, payload));
            let count = if idx == 0 { repeats_of_first } else { 1 };
            for _ in 0..count {
                content_refs.push(Object::Reference(sid));
            }
        }
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font_id },
                "XObject" => dictionary! { "Im1" => img_id },
            },
            "Contents" => content_refs,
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

    // Case 1: repeated small stream with XObject resource (85-4 shape) stays
    // linear with one live state and preserves visible text.
    let repeated_pdf = build_page(vec![small_stream.clone()], 512);
    let mut source =
        SourcePdf::open_append_base(&repeated_pdf[..], repeated_pdf.len() as u64).unwrap();
    let mut incremental = source.take_append_base().unwrap();
    let page_id = *incremental
        .previous_document
        .get_pages()
        .values()
        .next()
        .unwrap();
    incremental
        .opt_clone_object_to_new_document(page_id)
        .unwrap();
    let stripped = strip_previous_ocr_text(
        &mut incremental,
        Some(&source as StructuralSource),
        page_id,
        StripHiddenText::All,
    )
    .unwrap();
    assert!(stripped.removed_layer_fonts.is_empty());
    assert!(stripped
        .kept_fonts
        .as_ref()
        .unwrap()
        .contains(b"F1".as_slice()));

    // Case 2: hidden text in one stream + deep-failing sibling refuses the whole page
    // in either order without copying scan state.
    for streams in [
        vec![
            b"BT /F1 12 Tf 3 Tr (hidden) Tj ET".to_vec(),
            deep_fail.clone(),
        ],
        vec![deep_fail, b"BT /F1 12 Tf 3 Tr (hidden) Tj ET".to_vec()],
    ] {
        let broken_pdf = build_page(streams, 1);
        let mut source =
            SourcePdf::open_append_base(&broken_pdf[..], broken_pdf.len() as u64).unwrap();
        let mut incremental = source.take_append_base().unwrap();
        let page_id = *incremental
            .previous_document
            .get_pages()
            .values()
            .next()
            .unwrap();
        incremental
            .opt_clone_object_to_new_document(page_id)
            .unwrap();
        let Err(err) = strip_previous_ocr_text(
            &mut incremental,
            Some(&source as StructuralSource),
            page_id,
            StripHiddenText::All,
        ) else {
            panic!("expected whole-page refusal on incomplete sibling");
        };
        assert!(
            err.to_string().contains("completely decoded"),
            "expected whole-page refusal on incomplete sibling, got: {err}"
        );
    }
}
