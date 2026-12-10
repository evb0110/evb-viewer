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
