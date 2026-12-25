#[test]
fn page_edits_refuse_wrong_page_lists_and_positions() {
    let input = build_labeled_pages_pdf(&["A", "B", "C"], None);
    let other = build_labeled_pages_pdf(&["X"], None);
    let refusal = |edit| {
        let refused = page_structure_bytes(edit, &[&input]);
        refused.err().map_or("accepted".into(), |error| error.to_string())
    };
    for (edit, message) in [
        (PageStructureEdit::Delete(&[]), "non-empty"),
        (PageStructureEdit::Delete(&[0]), "invalid page number 0"),
        (PageStructureEdit::Delete(&[4]), "out of range 1-3"),
        (PageStructureEdit::Delete(&[2, 2]), "duplicate page number 2"),
        (PageStructureEdit::Extract(&[1, 4]), "out of range 1-3"),
        (PageStructureEdit::Extract(&[1, 1]), "duplicate page number 1"),
        (PageStructureEdit::Reorder(&[2, 1]), "missing page 3"),
        (PageStructureEdit::Reorder(&[1, 1, 3]), "duplicate page number 1"),
        (PageStructureEdit::Reorder(&[1, 2, 4]), "out of range 1-3"),
    ] {
        let error = refusal(edit);
        assert!(error.contains(message), "{message}: {error}");
    }
    let error = insert_browser_pdf_pages(&input, &other, 4).err().unwrap().to_string();
    assert!(error.contains("Invalid afterPage"), "{error}");
}

#[test]
fn insert_reaches_both_ends_and_merge_keeps_the_order_of_three_files() {
    let main = build_labeled_pages_pdf(&["A", "B"], None);
    let x = build_labeled_pages_pdf(&["X"], None);
    let y = build_labeled_pages_pdf(&["Y"], None);
    let order = |bytes: &[u8]| {
        page_content_strings(&Document::load_mem(bytes).unwrap())
            .iter()
            .map(|text| text.split(['(', ')']).nth(1).unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    for (after, expected) in [(0, ["X", "A", "B"]), (1, ["A", "X", "B"]), (2, ["A", "B", "X"])] {
        let saved = insert_browser_pdf_pages(&main, &x, after).unwrap();
        assert_eq!(order(&saved.data), expected, "after {after}");
    }
    let merged = page_structure_bytes(PageStructureEdit::Merge, &[&main, &y, &x]).unwrap();
    assert_eq!(order(&merged.data), ["A", "B", "Y", "X"]);
}

#[test]
fn one_save_crops_each_page_by_its_own_margins() {
    let input = build_labeled_pages_pdf(&["A", "B", "C"], None);
    let mutations = read_native_mutations_bytes(
        br#"{"pageCrops":[
            {"pageIndex":2,"top":1,"bottom":2,"left":3,"right":4},
            {"pageIndex":0,"top":10,"bottom":20,"left":30,"right":40}]}"#,
    )
    .unwrap();
    let saved = append_native_mutations_to_bytes(&input, &mutations, "D:20260923000000Z").unwrap();
    let saved = Document::load_mem(&saved.data).unwrap();
    let pages = saved.get_pages();
    assert_eq!(crop_box(&saved, pages[&1]), [30.0, 20.0, 160.0, 90.0]);
    assert!(saved.get_dictionary(pages[&2]).unwrap().get(b"CropBox").is_err());
    assert_eq!(crop_box(&saved, pages[&3]), [3.0, 2.0, 196.0, 99.0]);
}
