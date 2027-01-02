//! Recorded engine inputs and independent §8.1 expectations. Horizontal
//! probes use Identity-H, 20 pt at (100,700), ascent 800, descent -200.
//! Each scalar advances 500 units except space (300), i (250), emoji and
//! the ffi ligature (1000), and the Syriac vowel (0). The second baseline
//! is 650. The source glyph order of the mixed line is "abc םלוע 123".
//! Vertical and empty pages are tests/fixtures/browser/search/vertical.pdf
//! and native/pdf-page-ops/tests/fixtures/semtext/blank.pdf, page one.
//! Search entries retain the three page-window fields of search/pages for the
//! indicated logical page strings. None of the expected quads come from
//! the Rust code under test.
use super::*;

fn corpus() -> Value {
    serde_json::from_str(include_str!("engine.json")).unwrap()
}

fn inventory(name: &str) -> Inventory {
    Inventory::from_data(corpus()[name].take()).unwrap()
}

fn hits(name: &str, options: Value) -> Vec<Occurrence> {
    let data = corpus();
    let sample = data["search"]
        .as_array()
        .unwrap()
        .iter()
        .find(|sample| sample["page"] == name && sample["options"] == options)
        .unwrap();
    serde_json::from_value(sample["hits"].clone()).unwrap()
}

fn drag(page: &Inventory, start: [f64; 2], end: [f64; 2]) -> Selection<'_> {
    let (a, b) = (page.hit(start).unwrap(), page.hit(end).unwrap());
    let selected = page.select(a, b).unwrap();
    assert_eq!(selected, page.select(b, a).unwrap());
    selected
}

#[test]
fn syllable_keeps_the_vowel_when_selected_or_found() {
    let page = inventory("syriac");
    assert_eq!(page.text(), "ܫܠܡܐ\nܫܠܵܡܵܐ");
    let found = |word| {
        hits("syriac", json!({"query":word}))
            .iter()
            .map(|hit| page.occurrence(hit).unwrap().text)
            .collect::<Vec<_>>()
    };
    assert_eq!(found("ܫܠܡܐ"), ["ܫܠܡܐ", "ܫܠܵܡܵܐ"]);
    assert_eq!(found("ܫܠܵܡܵܐ"), ["ܫܠܵܡܵܐ"]);
    let lamedh = drag(&page, [129., 650.], [121., 650.]);
    assert_eq!(lamedh.text, "ܠܵ");
    assert_eq!(lamedh.utf16, 6..8);
    assert_eq!(lamedh.bytes, 11..15);
    assert_eq!(
        lamedh.quads,
        [[120., 666., 130., 666., 120., 646., 130., 646.]]
    );
    assert!(page.select(6, 7).is_err());
    let both = page.select(11, 0).unwrap();
    assert_eq!(both.text, "ܫܠܡܐ\nܫܠܵܡܵܐ");
    assert_eq!(both.quads.len(), 2);
}

#[test]
fn a_mark_gives_back_the_words_whose_middle_it_covers() {
    use crate::pilot_edit::geometry::Rect;
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        user_unit: 1.,
        rotation: 0,
    };
    let mark = |[left, bottom, right, top]: [f64; 4]| Rect {
        left: left / 612.,
        top: (792. - top) / 792.,
        width: (right - left) / 612.,
        height: (top - bottom) / 792.,
    };
    // A loose mark that reaches a little into its neighbours does not take them.
    let text = inventory("mixed");
    let word = drag(&text, [203., 700.], [167., 700.]);
    let loose: Vec<Rect> = word
        .quads
        .iter()
        .map(|[l, top, r, _, _, bottom, ..]| mark([l - 2., bottom - 2., r + 2., top + 2.]))
        .collect();
    assert_eq!(text.words_under(page, &loose), word.text.trim());

    // A syllable keeps its vowels, and two lines read as one passage.
    let text = inventory("syriac");
    let first = mark([99., 690., 141., 722.]);
    let second = mark([99., 640., 141., 672.]);
    assert_eq!(text.words_under(page, &[second]), "ܫܠܵܡܵܐ");
    assert_eq!(text.words_under(page, &[second, first]), "ܫܠܡܐ ܫܠܵܡܵܐ");
    assert_eq!(text.words_under(page, &[mark([300., 0., 400., 90.])]), "");

    // A word split at a line end is one word again.
    let mut data = corpus()["plain"].take();
    let items = data["content"]["items"].as_array_mut().unwrap();
    let mut second = items[0].clone();
    items[0]["str"] = json!("of-");
    items[0]["hasEOL"] = json!(true);
    second["str"] = json!("fice");
    second["transform"][5] = json!(650.);
    items.push(second);
    let text = Inventory::from_data(data).unwrap();
    let lines = [mark([99., 690., 160., 722.]), mark([99., 640., 160., 672.])];
    assert_eq!(text.words_under(page, &lines), "office");
}

#[test]
fn skewed_marked_run_uses_its_own_axes_after_zoom() {
    // Apply a known shear to the recorded pointed run. In PDF space the
    // lamedh's top moves 8 points right and its bottom 2 points left.
    let mut data = corpus()["syriac"].take();
    data["content"]["items"][1]["transform"][2] = json!(10.);
    let page = Inventory::from_data(data).unwrap();
    let matrix = [2., 0., 0., -2., -40., 1584.];
    let anchor = page.hit_projected(matrix, [232., 256.]).unwrap();
    let focus = page.hit_projected(matrix, [216., 256.]).unwrap();
    let selected = page.select(anchor, focus).unwrap();
    assert_eq!(selected.text, "ܠܵ");
    assert_eq!(
        selected.quads,
        [[128., 666., 138., 666., 118., 646., 128., 646.]]
    );
    // Beside the line in its band, the run's visual left edge answers: this right-to-left line's end.
    let beside = page.hit([102., 664.]).unwrap();
    assert_eq!(
        page.select(anchor, beside).unwrap().text,
        "ܠ\u{735}ܡ\u{735}ܐ"
    );
    // Above every text band nothing is hit.
    assert_eq!(page.hit([102., 760.]), None);
}

#[test]
fn normalized_hits_keep_the_original_ligature_and_separate_ordinals() {
    let page = inventory("ligature");
    assert_eq!(page.text(), "oﬃce");
    let office = hits("ligature", json!({"query":"office"}));
    assert_eq!(office.len(), 1);
    let selection = page.occurrence(&office[0]).unwrap();
    assert_eq!(selection.utf16, 0..4);
    assert_eq!(selection.text, "oﬃce");
    let ffi = hits("ligature", json!({"query":"ffi"}));
    assert_eq!(ffi.len(), 1);
    assert_eq!(page.occurrence(&ffi[0]).unwrap().text, "ﬃ");
    let plain = inventory("plain");
    for (window, index) in [
        (json!(0), 0),
        (json!(1), 1),
        (json!("last"), 1),
        (json!(0), 0),
    ] {
        let options = json!({"query":"f","limit":1,"resultOffset":window});
        let ligatures = hits("ligature", options.clone());
        let letters = hits("plain", options);
        assert_eq!((ligatures.len(), letters.len()), (1, 1));
        let ligature = page.occurrence(&ligatures[0]).unwrap();
        let letter = plain.occurrence(&letters[0]).unwrap();
        assert_eq!(ligature.page_match_index, Some(index));
        assert_eq!(ligature.utf16, 1..2);
        assert_eq!(ligature.bytes, 1..4);
        assert_eq!(ligature.text, "ﬃ");
        assert_eq!(
            ligature.quads,
            [[110., 716., 130., 716., 110., 696., 130., 696.]]
        );
        assert_eq!(letter.utf16, 1 + index..2 + index);
        assert_eq!(letter.text, "f");
    }
}

#[test]
fn emoji_boundaries_are_neither_bytes_nor_scalar_counts() {
    let page = inventory("emoji");
    assert_eq!(page.text(), "A😀");
    assert_eq!(page.items().collect::<Vec<_>>(), [(0, 0..5)]);
    let emoji = drag(&page, [110., 700.], [130., 700.]);
    assert_eq!((emoji.text, emoji.utf16, emoji.bytes), ("😀", 1..3, 1..5));
    assert!(page.select(0, 2).is_err());
    assert!(page.select(0, 4).is_err());
    assert!(page.select(3, 3).unwrap().quads.is_empty());
    assert_eq!(page.select(3, 0).unwrap().text, "A😀");
}

// 612 by 792 points, PDF bottom-left to unrounded page-local layout space.
const TURNS: [[f64; 6]; 4] = [
    [1., 0., 0., -1., 0., 792.],
    [0., 1., 1., 0., 0., 0.],
    [-1., 0., 0., 1., 612., 0.],
    [0., -1., -1., 0., 792., 612.],
];

#[test]
fn active_bidi_selection_does_not_paint_intervening_digits() {
    let page = inventory("mixed");
    assert_eq!(page.text(), "123 עולם abc");
    let selected = drag(&page, [203., 700.], [167., 700.]);
    assert_eq!(selected.utf16, 2..5);
    assert_eq!(
        selected.quads,
        [
            [166., 716., 182., 716., 166., 696., 182., 696.],
            [202., 716., 212., 716., 202., 696., 212., 696.],
        ]
    );
    let drags = [
        ([203., 92.], [167., 92.]),
        ([700., 203.], [700., 167.]),
        ([409., 700.], [445., 700.]),
        ([92., 409.], [92., 445.]),
    ];
    for (matrix, (start, end)) in TURNS.into_iter().zip(drags) {
        let anchor = page.hit_projected(matrix, start).unwrap();
        let focus = page.hit_projected(matrix, end).unwrap();
        let turned = page.select(anchor, focus).unwrap();
        assert_eq!(turned.project(matrix).len(), 2);
        assert_eq!(turned.text, "3 ע");
    }
}

#[test]
fn accessible_runs_keep_logical_order_and_rotated_character_bounds() {
    use accesskit::{Rect, TextDirection::*};
    for sample in ["syriac", "mixed", "emoji", "vertical", "ligature"] {
        let page = inventory(sample);
        for matrix in TURNS {
            let nodes = page.text_nodes(matrix, 2., Rect::ZERO, 100);
            let mut text = String::new();
            for (start, node) in nodes {
                assert_eq!(start, text.len());
                let value = node.value().unwrap();
                let bytes = node.character_lengths();
                assert_eq!(
                    bytes.iter().map(|&n| usize::from(n)).sum::<usize>(),
                    value.len()
                );
                assert_eq!(bytes.len(), node.character_positions().unwrap().len());
                assert_eq!(bytes.len(), node.character_widths().unwrap().len());
                assert!(node.character_positions().unwrap().is_sorted());
                text.push_str(value);
            }
            assert_eq!(text, page.text());
        }
    }
    let vertical = inventory("vertical");
    for (matrix, direction) in
        TURNS
            .into_iter()
            .zip([TopToBottom, RightToLeft, BottomToTop, LeftToRight])
    {
        let nodes = vertical.text_nodes(matrix, 2., Rect::ZERO, 100);
        let node = &nodes[0].1;
        assert_eq!(node.text_direction(), Some(direction));
        assert_eq!(node.character_lengths(), [3; 4]);
        assert_eq!(node.character_positions().unwrap(), [0., 40., 80., 120.]);
        assert_eq!(node.character_widths().unwrap(), [40.; 4]);
    }
    let mixed = inventory("mixed");
    let nodes = mixed.text_nodes(TURNS[0], 1., Rect::ZERO, 100);
    assert!(
        nodes
            .iter()
            .any(|(_, n)| n.text_direction() == Some(RightToLeft))
    );
    let fallback = mixed.text_nodes(TURNS[0], 1., Rect::ZERO, 1);
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].1.value(), Some(mixed.text()));
}

#[test]
fn vertical_japanese_advances_down_and_rotates_with_the_page() {
    let page = inventory("vertical");
    assert_eq!(page.text(), "日本語文");
    let selected = drag(&page, [200., 660.], [200., 640.]);
    assert_eq!(selected.text, "語");
    assert_eq!(selected.utf16, 2..3);
    assert_eq!(selected.bytes, 6..9);
    let expected = [
        [210., 132., 210., 152., 190., 132., 190., 152.],
        [660., 210., 640., 210., 660., 190., 640., 190.],
        [402., 660., 402., 640., 422., 660., 422., 640.],
        [132., 402., 152., 402., 132., 422., 152., 422.],
    ];
    for (matrix, quad) in TURNS.into_iter().zip(expected) {
        assert_eq!(selected.project(matrix), [quad]);
        let start = [(quad[0] + quad[4]) / 2., (quad[1] + quad[5]) / 2.];
        let end = [(quad[2] + quad[6]) / 2., (quad[3] + quad[7]) / 2.];
        assert_eq!(page.hit_projected(matrix, start), Some(2));
        assert_eq!(page.hit_projected(matrix, end), Some(3));
    }
}

#[test]
fn empty_page_is_distinct_from_a_declined_or_wrong_reply() {
    assert_eq!(text_query(1), corpus()["query"]);
    let blank = inventory("empty");
    assert_eq!(blank.text(), "");
    assert!(!blank.incomplete());
    assert_eq!(blank.hit([100., 700.]), None);
    assert!(Inventory::from_data(json!({"kind":"text","content":null})).is_err());
    assert!(Inventory::from_data(json!({"kind":"page"})).is_err());
}

// Exercise the same page placements, inventory handoff and input path used by
// the viewport. Page 2 starts at y=812 in a 1:1 continuous layout.
fn placed(number: usize) -> layer::Placement {
    let y = (number - 1) as f64 * 812.;
    layer::Placement {
        number,
        matrix: [1., 0., 0., -1., 0., 792. + y],
        bounds: gpui::Bounds::new(
            pointer(0., y as f32),
            gpui::size(gpui::px(612.), gpui::px(792.)),
        ),
        view: [0., 0., 612., 792.],
    }
}

fn pointer(x: f32, y: f32) -> gpui::Point<gpui::Pixels> {
    gpui::point(gpui::px(x), gpui::px(y))
}

#[test]
fn scroll_during_read_then_reverse_drag_and_unmount() {
    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    assert_eq!(text.request(1, 1), Some(text_query(1)));
    text.place([placed(2)].into_iter());
    assert!(
        text.receive(1, Some(layer::PageData::Text(inventory("mixed"))))
            .is_none()
    );
    assert_eq!(text.bytes(), 0);
    assert_eq!(text.request(2, 2), Some(text_query(2)));
    text.receive(2, Some(layer::PageData::Text(inventory("emoji"))));
    text.place([placed(2), placed(1)].into_iter());
    assert_eq!(text.request(3, 2), Some(text_query(1)));
    text.receive(3, Some(layer::PageData::Text(inventory("ligature"))));
    text.begin(pointer(130., 904.), 1);
    assert!(text.extend(pointer(110., 92.)));
    assert_eq!(text.copy_text(), "ﬃce\nA😀");
    assert_eq!(
        text.selected()
            .iter()
            .map(|(page, _)| *page)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(text.copied_pages(), Some((1, 2)));
    // AccessKit addresses scalar positions in the actual nodes of this
    // frame. The emoji is one position, two UTF-16 units and four bytes.
    let mut partial = text.reading_selection().unwrap();
    partial.run(1, accesskit::NodeId(10), 0, &[1, 3, 1, 1]);
    assert!(partial.finish().is_none());
    let mut exposed = text.reading_selection().unwrap();
    exposed.run(1, accesskit::NodeId(10), 0, &[1, 3, 1, 1]);
    exposed.run(2, accesskit::NodeId(20), 0, &[1, 4]);
    let range = exposed.finish().unwrap();
    assert_eq!(range.anchor.node, accesskit::NodeId(20));
    assert_eq!(range.anchor.character_index, 2);
    assert_eq!(range.focus.node, accesskit::NodeId(10));
    assert_eq!(range.focus.character_index, 1);
    text.place([placed(1)].into_iter());
    assert_eq!(text.copy_text(), "ﬃce\nA😀");
    assert!(text.reading_selection().unwrap().finish().is_none());
    assert!(text.extend(pointer(150., 92.)));
    assert_eq!(text.copy_text(), "A😀");
    // The selection starts at the end of page 1 and takes nothing from it.
    assert_eq!(text.copied_pages(), Some((2, 2)));
    text.place(std::iter::empty());
    assert_eq!(text.copy_text(), "A😀");
    text.clear();
    assert_eq!(text.bytes(), 0);
}

#[test]
fn scrolling_past_both_ends_retains_text_but_no_page_targets() {
    let mut text = layer::Layer::default();
    for n in 1..=3 {
        text.place([placed(n)].into_iter());
        assert_eq!(text.request(n as u64, n), Some(text_query(n as u32)));
        text.receive(n as u64, Some(layer::PageData::Text(inventory("emoji"))));
        if n == 1 {
            text.begin(pointer(110., 92.), 1);
        } else {
            assert!(text.extend(pointer(130., 92. + (n - 1) as f32 * 812.)));
        }
    }
    text.end();
    let expected = "😀\nA😀\nA😀";
    assert_eq!(text.copy_text(), expected);
    let bytes = text.bytes();
    text.place(std::iter::empty());
    assert_eq!(text.copy_text(), expected);
    assert_eq!(text.bytes(), bytes);
    assert!(text.pdf_point(pointer(110., 92.)).is_none());
    text.place([placed(1)].into_iter());
    assert_eq!(text.copy_text(), expected);
    assert_eq!(text.bytes(), bytes);
    assert_eq!(text.request(5, 1).unwrap()["kind"], "structure");
    text.clear();
    assert_eq!(text.bytes(), bytes / 3);
}

#[test]
fn asking_for_a_selection_slices_only_its_end_pages() {
    let mut text = layer::Layer::default();
    for n in 1..=6 {
        text.place((1..=n).map(placed));
        assert_eq!(text.request(n as u64, n), Some(text_query(n as u32)));
        let data = Some(layer::PageData::Text(inventory("emoji")));
        text.receive(n as u64, data);
    }
    assert!(text.select_all());
    SELECTS.set(0);
    assert!(text.has_selection());
    assert_eq!(SELECTS.get(), 2, "the pages between are selected whole");
    assert_eq!(text.selected().len(), 6);
}

#[test]
fn shift_click_reads_a_page_that_left_before_it_was_in_the_range() {
    let mut text = layer::Layer::default();
    let load = |text: &mut layer::Layer, n: usize| {
        text.place([placed(n)].into_iter());
        assert_eq!(text.request(n as u64, n), Some(text_query(n as u32)));
        let data = Some(layer::PageData::Text(inventory("emoji")));
        text.receive(n as u64, data);
    };
    load(&mut text, 1);
    text.begin(pointer(110., 92.), 1);
    text.end();
    load(&mut text, 2);
    load(&mut text, 3);
    text.shift_click(pointer(130., 92. + 2. * 812.));
    text.end();
    assert!(!text.has_selection(), "page 2 is not here yet");
    assert_eq!(text.request(4, 3), Some(text_query(2)));
    text.receive(4, Some(layer::PageData::Text(inventory("emoji"))));
    assert!(text.has_selection());
    assert_eq!(text.copy_text(), "😀\nA😀\nA😀");
    assert_eq!(text.request(5, 3).unwrap()["kind"], "structure");
}

#[test]
fn fit_bounding_links_keep_their_height() {
    let page = crate::layout::PageBox {
        view_box: [0., 0., 600., 800.],
        user_unit: 1.,
        rotation: 0,
    };
    for (dest, expected) in [
        (json!([0, {"name":"FitBH"}, 560]), 0.3),
        (json!([0, {"name":"FitR"}, 100, 100, 300, 340]), 0.575),
    ] {
        let mut text = linked_page(json!([
            {"subtype":"Link","id":"a","rect":[100,680,150,720],"dest":dest}
        ]));
        text.place([placed(1)].into_iter());
        let Some(layer::LinkTarget::Page(1, at)) = text.target_at(pointer(120., 92.)) else {
            panic!("no link");
        };
        assert_eq!(at.fractions(page, 0)[1], Some(expected));
    }
}

/// `linked_page` without links, with text that could not all be read.
pub(crate) fn page_with_unreadable_text() -> layer::Layer {
    page_of(inventory_partial(), json!([]))
}

pub(crate) fn linked_page(annotations: Value) -> layer::Layer {
    page_of(inventory("emoji"), annotations)
}

fn page_of(page: Inventory, annotations: Value) -> layer::Layer {
    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    text.request(1, 1);
    text.receive(1, Some(layer::PageData::Text(page)));
    text.request(1, 1);
    text.receive(1, Some(layer::PageData::Structure(None)));
    text.request(1, 1);
    text.receive(
        1,
        layer::PageData::decode(json!({"kind":"annotations","annotations":annotations})),
    );
    text
}

#[test]
fn an_unplaced_widget_does_not_hide_links_or_invite_visible_passwords() {
    let page = linked_page(json!([
        {"subtype":"Widget","fieldType":"Tx"},
        {"subtype":"Link","id":"a","rect":[100,680,150,720],"dest":[1]},
        {"subtype":"Widget","fieldType":"Tx","rect":[200,680,250,720],"password":true},
        {"subtype":"Widget","fieldType":"Tx","rect":[300,680,350,720]}
    ]));
    assert!(page.target_at(pointer(110., 92.)).is_some());
    assert!(!page.form_field_at(pointer(210., 92.)));
    assert!(page.form_field_at(pointer(310., 92.)));
}

#[test]
fn form_fields_follow_the_placed_page_after_a_quarter_turn() {
    let mut page = linked_page(json!([
        {"subtype":"Widget", "fieldType":"Ch", "rect":[140,230,100,200]},
        {"subtype":"Widget", "fieldType":"Btn", "rect":[320,400,350,450]},
        {"subtype":"Widget", "fieldType":"Sig", "rect":[10,20,40,50]}
    ]));
    assert!(page.form_field_at(pointer(110., 582.)));
    page.place(
        [layer::Placement {
            matrix: TURNS[1],
            ..placed(1)
        }]
        .into_iter(),
    );
    assert!(!page.form_field_at(pointer(110., 582.)));
    assert!(page.form_field_at(pointer(210., 110.)));
    assert!(page.form_field_at(pointer(420., 330.)));
    assert!(!page.form_field_at(pointer(30., 20.)));
}

#[test]
fn a_link_follows_a_click_on_release_but_a_drag_and_shift_click_select() {
    let mut text = linked_page(json!([
        {"subtype":"Link","id":"a","rect":[100,680,150,720],"dest":[1]}
    ]));
    let from = pointer(110., 92.);
    let to = pointer(130., 92.);
    assert_eq!(text.cursor(from), gpui::CursorStyle::PointingHand);
    assert_eq!(text.cursor(pointer(450., 92.)), gpui::CursorStyle::Arrow);
    text.begin(from, 1);
    let link = text.release(pointer(113., 96.)).unwrap();
    assert_eq!(
        text.link_target(link),
        Some(layer::LinkTarget::Page(2, Default::default()))
    );
    assert!(text.copy_text().is_empty());
    let mut after_jump = text.clone();
    after_jump.place(std::iter::empty());
    assert_eq!(after_jump.bytes(), 0, "a click keeps no selected text");
    text.begin(from, 1);
    assert!(text.release(to).is_none(), "release alone can end a drag");
    assert_eq!(text.copy_text(), "😀");
    text.begin(from, 1);
    text.extend(to);
    assert!(
        text.release(from).is_none(),
        "returning to the start is still a drag"
    );
    text.shift_click(to);
    assert!(text.release(to).is_none());
    assert_eq!(text.copy_text(), "😀");
    assert!(text.selected_at(pointer(120., 92.)));
    assert!(!text.selected_at(pointer(103., 92.)));
    assert!(!text.dragging());
}

#[test]
fn a_drag_accelerates_outside_the_view_and_stops_on_release() {
    let mut text = linked_page(json!([]));
    let viewport = gpui::Bounds::from_corners(pointer(0., 20.), pointer(612., 300.));
    let start = pointer(110., 92.);
    assert_eq!(text.cursor(start), gpui::CursorStyle::IBeam);
    text.begin(start, 1);
    assert_eq!(text.drag_edge(viewport, start), 0.);
    let near = text.drag_edge(viewport, pointer(130., 310.));
    assert!(near > 0.);
    assert!(text.drag_edge(viewport, pointer(130., 352.)) > near);
    assert_eq!(text.drag_edge(viewport, pointer(130., 10.)), -near);
    text.release(start);
    assert_eq!(text.drag_edge(viewport, pointer(130., 352.)), 0.);
}

#[test]
fn selection_keeps_pdf_quads_after_view_rotation_and_escape_clears_it() {
    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    text.request(1, 1);
    text.receive(1, Some(layer::PageData::Text(inventory("mixed"))));
    text.begin(pointer(203., 92.), 1);
    text.extend(pointer(167., 92.));
    text.end();
    let original = text.selected()[0].1.quads.clone();
    text.place(
        [layer::Placement {
            matrix: TURNS[1],
            ..placed(1)
        }]
        .into_iter(),
    );
    assert_eq!(text.copy_text(), "3 ע");
    assert_eq!(text.selected()[0].1.quads, original);
    // After its text, a page's structure tree is read (M16).
    assert_eq!(
        text.request(2, 1),
        Some(serde_json::json!({"kind": "structure", "pageNumber": 1}))
    );
    text.clear();
    assert!(text.copy_text().is_empty());
}

#[test]
fn broken_and_oversized_text_reads_leave_other_pages_usable() {
    let mut text = layer::Layer::default();
    text.place([placed(1), placed(2), placed(3)].into_iter());
    assert_eq!(text.request(1, 1), Some(text_query(1)));
    text.lost_in_flight();
    assert_eq!(text.status(1), layer::TextStatus::Unavailable);
    assert_eq!(text.request(1, 1), Some(text_query(2)));
    let mut too_large = inventory("emoji");
    too_large.text.reserve(layer::MAX_SINGLE_PAGE_TEXT_BYTES);
    text.receive(1, Some(layer::PageData::Text(too_large)));
    assert_eq!(text.status(2), layer::TextStatus::Unavailable);
    assert_eq!(text.bytes(), 0);
    assert_eq!(text.request(1, 1), Some(text_query(3)));
    text.receive(1, Some(layer::PageData::Text(inventory("emoji"))));
    // Every text read comes before any structure read.
    assert_eq!(
        text.request(1, 1),
        Some(serde_json::json!({"kind": "structure", "pageNumber": 1}))
    );
    text.begin(pointer(110., 1716.), 1);
    text.extend(pointer(130., 1716.));
    assert_eq!(text.copy_text(), "😀");
}

#[test]
fn a_lost_link_answer_spares_a_page_that_left_and_came_back() {
    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    text.request(1, 1);
    text.receive(1, Some(layer::PageData::Text(inventory("mixed"))));
    text.request(1, 1);
    text.receive(
        1,
        layer::PageData::decode(json!({"kind":"structure","tree":null})),
    );
    text.request(1, 1);
    text.receive(
        1,
        layer::PageData::decode(json!({
            "kind":"annotations", "nextIndex":null,
            "annotations":[{"subtype":"Link", "id":"7R", "rect":[0,0,10,10], "dest":"chapter"}]
        })),
    );
    assert!(
        text.request(1, 1).is_some(),
        "the named target is asked for"
    );
    // Scrolled away and back while the engine is still busy with it.
    text.place([placed(2)].into_iter());
    text.place([placed(1)].into_iter());
    text.lost_in_flight();
    assert_eq!(text.request(2, 1), Some(text_query(1)));
}

#[test]
fn a_late_link_answer_spares_a_page_that_left_and_came_back() {
    let mut text = linked_page(json!([
        {"subtype":"Link","id":"a","rect":[100,680,150,720],"dest":"anchor"}
    ]));
    assert_eq!(text.request(2, 1).unwrap()["kind"], "destination");
    text.place([placed(2)].into_iter());
    text.place([placed(1)].into_iter());
    text.receive(
        2,
        layer::PageData::decode(json!({"kind":"destination","destination":null})),
    );
    assert_eq!(text.request(3, 1), Some(text_query(1)));
}

#[test]
fn saved_notes_follow_visible_pages_and_reject_stale_or_repeated_cursors() {
    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    text.request(1, 1);
    text.receive(1, Some(layer::PageData::Text(inventory("mixed"))));
    let text_bytes = text.bytes();
    // Without notes, the structure and then the links are read (M16).
    assert_eq!(text.request(1, 1).unwrap()["kind"], "structure");
    text.receive(
        1,
        layer::PageData::decode(json!({"kind":"structure","tree":null})),
    );
    let links = json!({"kind":"annotations","pageNumber":1,"intent":"display","startIndex":0});
    assert_eq!(text.request(1, 1), Some(links));
    text.lost_in_flight();
    assert!(text.request(1, 1).is_none());
    text.read_notes = true;
    let first = json!({"kind":"annotations","pageNumber":1,"intent":"display","startIndex":0});
    assert_eq!(text.request(1, 1), Some(first));
    assert!(text.request(1, 1).is_none());
    let batch = || {
        layer::PageData::decode(json!({
            "kind":"annotations", "nextIndex":2,
            "annotations":[{"subtype":"Highlight"}, {"subtype":"FreeText",
                "id":"18R", "rect":[0,5,120,24], "contentsObj":{"str":"ܫܠܳܡܳܐ"}}]
        }))
    };
    // An answer to another request is not this one's.
    text.receive(7, batch());
    assert_eq!(text.bytes(), text_bytes);
    assert!(
        text.request(8, 1).is_none(),
        "the original read is still owed"
    );
    text.receive(1, batch());
    assert!(text.bytes() > text_bytes);
    assert_eq!(text.request(2, 1).unwrap()["startIndex"], 2);
    text.receive(
        2,
        layer::PageData::decode(json!({
            "kind":"annotations", "nextIndex":2, "annotations":[]
        })),
    );
    assert!(text.request(2, 1).is_none());
    text.place(std::iter::empty());
    assert_eq!(text.bytes(), 0);
}

#[test]
fn tab_visits_only_visible_resolved_links_and_retires_the_departing_page() {
    let mut text = layer::Layer::default();
    let viewport = placed(1).bounds;
    text.place([placed(1)].into_iter());
    text.request(1, 1);
    text.receive(1, Some(layer::PageData::Text(inventory("mixed"))));
    assert_eq!(text.request(1, 1).unwrap()["kind"], "structure");
    text.receive(1, Some(layer::PageData::Structure(None)));
    assert_eq!(text.request(1, 1).unwrap()["kind"], "annotations");
    text.receive(
        1,
        layer::PageData::decode(json!({
            "kind":"annotations",
            "annotations":[
                {"subtype":"Link","id":"a","rect":[10,600,30,630],"dest":[1]},
                {"subtype":"Link","id":"b","rect":[10,510,30,550]},
                {"subtype":"Link","id":"c","rect":[10,400,30,420],"dest":[3]},
                {"subtype":"Link","id":"d","rect":[10,0,30,25],"dest":[7]}
            ]
        })),
    );
    let visible = gpui::Bounds::from_corners(viewport.origin, pointer(612., 550.));
    assert!(!text.step_link(true, visible));
    assert!(text.step_link(false, visible));
    assert!(text.step_link(false, visible));
    let c = text.leave_link().unwrap();
    assert_eq!(
        text.link_target(c),
        Some(layer::LinkTarget::Page(4, Default::default()))
    );
    text.focus_link(c);
    assert!(text.step_link(true, visible));
    let a = text.leave_link().unwrap();
    assert_eq!(
        text.link_target(a),
        Some(layer::LinkTarget::Page(2, Default::default()))
    );
    text.focus_link(a);
    assert!(text.step_link(true, visible));
    assert!(text.leave_link().is_none());
    text.focus_link(c);
    assert!(!text.step_link(false, visible));
    text.focus_link(c);
    text.retain_visible_link(gpui::Bounds::from_corners(
        viewport.origin,
        pointer(612., 250.),
    ));
    assert!(text.leave_link().is_none());
    text.focus_link(a);
    text.place([placed(2)].into_iter());
    text.retain_visible_link(viewport);
    assert!(text.leave_link().is_none());
    assert!(text.link_target(a).is_none());
}

#[test]
fn a_refused_annotation_read_does_not_retire_valid_text() {
    let mut text = layer::Layer::default();
    text.read_notes = true;
    text.place([placed(1)].into_iter());
    text.request(1, 1);
    text.receive(1, Some(layer::PageData::Text(inventory("mixed"))));
    let before = text.bytes();
    assert_eq!(text.request(1, 1).unwrap()["kind"], "annotations");
    text.lost_in_flight();
    // Structure and links still follow; a refusal of each ends only it.
    assert_eq!(text.request(1, 1).unwrap()["kind"], "structure");
    text.lost_in_flight();
    assert_eq!(text.request(1, 1).unwrap()["kind"], "annotations");
    text.lost_in_flight();
    assert!(text.request(1, 1).is_none());
    assert_eq!(text.status(1), layer::TextStatus::Ready);
    assert_eq!(text.bytes(), before);
}

pub(crate) fn inventory_empty() -> Inventory {
    inventory("empty")
}

pub(crate) fn inventory_partial() -> Inventory {
    let mut partial = inventory("emoji");
    partial.incomplete = true;
    partial
}

#[test]
fn text_status_uses_non_user_facing_diagnostic_enum() {
    let mut text = layer::Layer::default();
    text.place([placed(1), placed(2), placed(3), placed(4)].into_iter());
    assert_eq!(text.status(1), layer::TextStatus::Pending);
    assert_eq!(text.status(1).as_str(), "pending");

    // Empty / scanned page without selectable text.
    assert!(text.request(1, 1).is_some());
    text.receive(1, Some(layer::PageData::Text(inventory_empty())));
    assert_eq!(text.status(1), layer::TextStatus::Empty);
    assert_eq!(text.status(1).as_str(), "empty");

    // Partial / truncated text page.
    assert!(text.request(1, 1).is_some());
    text.receive(1, Some(layer::PageData::Text(inventory_partial())));
    assert_eq!(text.status(2), layer::TextStatus::Partial);
    assert_eq!(text.status(2).as_str(), "partial");
    assert!(!text.has_text_on(2), "the rest of the page may have none");

    // Failed / unavailable text read.
    assert!(text.request(1, 1).is_some());
    text.receive(1, None);
    assert_eq!(text.status(3), layer::TextStatus::Unavailable);
    assert_eq!(text.status(3).as_str(), "unavailable");

    // Normal complete text page.
    assert!(text.request(1, 1).is_some());
    text.receive(1, Some(layer::PageData::Text(inventory("emoji"))));
    assert_eq!(text.status(4), layer::TextStatus::Ready);
    assert_eq!(text.status(4).as_str(), "ready");
    assert!(text.has_text_on(4));
}

fn indexed_hit(page_match_index: usize, start_offset: usize, matched: &str) -> crate::search::Hit {
    crate::search::Hit {
        page_number: 9,
        page_match_index,
        match_index: 499 + page_match_index,
        start_offset,
        end_offset: start_offset + matched.encode_utf16().count(),
        excerpt: crate::search::Excerpt {
            prefix: false,
            suffix: false,
            before: String::new(),
            matched: matched.into(),
            after: String::new(),
        },
    }
}

#[test]
fn drifted_ocr_hits_without_a_worker_do_not_guess_by_page_ordinal() {
    use crate::search::Query;
    for (query, view, examples) in [
        (
            Query {
                text: r"M\d".into(),
                use_regex: true,
                ..Query::default()
            },
            "😀 M0 m1 M2 M3",
            [("M1", "m1"), ("M2", "M2")],
        ),
        (
            Query {
                text: "a.b".into(),
                ..Query::default()
            },
            "😀 axb a.b A.B a.b",
            [("a.b", "A.B"), ("a.b", "a.b")],
        ),
        (
            Query {
                text: "E 0".into(),
                match_case: true,
                whole_word: true,
                use_regex: false,
            },
            "😀 e 0 E 0 A’E 0 E 0c E   0 E 0",
            [("E 0", "E   0"), ("E 0", "E 0")],
        ),
    ] {
        let mut data = corpus()["plain"].take();
        data["content"]["items"][0]["str"] = json!(view);
        data["content"]["items"][0]["width"] = json!(180.);
        data["content"]["items"][0]["spaceWidth"] = json!(10.);
        for character in view.chars() {
            data["content"]["styles"]["f_5_0"]["charWidths"][character.to_string()] = json!(500);
        }
        let mut page = Inventory::from_data(data).unwrap();
        page.index_search([0., 0., 612., 792.]);
        let hits: Vec<_> = examples
            .iter()
            .enumerate()
            .map(|(i, &(indexed, _))| {
                let start = (i + 1) * (indexed.len() + 1);
                indexed_hit(i + 1, start, indexed)
            })
            .collect();
        let visuals = crate::search::visual::Visuals::default();
        for hit in &hits {
            assert!(
                page.visual_hit_range(&visuals, &query, &hits, hit)
                    .is_none()
            );
        }
    }
}

#[test]
fn an_item_offset_counts_the_utf16_text_before_the_item() {
    let mut data = corpus()["syriac"].take();
    let items = data["content"]["items"].as_array_mut().unwrap();
    // A vowel painted on its own begins inside the grapheme of the item before it.
    let mut vowel = items[0].clone();
    vowel["str"] = json!("\u{735}");
    vowel["hasEOL"] = json!(false);
    items[0]["hasEOL"] = json!(false);
    items.insert(1, vowel);
    let split = Inventory::from_data(data).unwrap();
    let inside = split.items().nth(1).unwrap().1.start;
    assert!(split.utf16_at_byte(inside).is_none(), "not a grapheme end");
    for page in [split, inventory("mixed"), inventory("emoji")] {
        for (entry, bytes) in page.items() {
            let before = page.text()[..bytes.start].encode_utf16().count();
            assert_eq!(page.item_offset(entry, 1), Some(before + 1));
        }
        assert_eq!(page.item_offset(usize::MAX, 0), None);
    }
}

// Like the engine, include the surrounding text with line breaks shown as spaces.
fn hit_with_context(page: &str, ordinal: usize, start: usize, matched: &str) -> crate::search::Hit {
    let mut hit = indexed_hit(ordinal, start, matched);
    let units: Vec<_> = page.replace('\n', " ").encode_utf16().collect();
    hit.excerpt.before = String::from_utf16(&units[..start]).unwrap();
    hit.excerpt.after = String::from_utf16(&units[hit.end_offset..]).unwrap();
    hit
}

/// M16: every engine hit of the corpus maps back through the search
/// projection's source map onto the same logical range of the inventory.
#[test]
fn search_hits_map_onto_the_inventory_through_the_projection() {
    let data = corpus();
    let mut checked = 0;
    for sample in data["search"].as_array().unwrap() {
        let mut page = inventory(sample["page"].as_str().unwrap());
        page.index_search([0., 0., 612., 792.]);
        let units: Vec<u16> = page.text().encode_utf16().collect();
        let range = |ordinal, start, matched: &str| {
            let hit = hit_with_context(page.text(), ordinal, start, matched);
            let query = crate::search::Query {
                text: matched.to_owned(),
                ..Default::default()
            };
            page.visual_hit_range(
                &Default::default(),
                &query,
                std::slice::from_ref(&hit),
                &hit,
            )
        };
        let occurrences: Vec<Occurrence> = serde_json::from_value(sample["hits"].clone()).unwrap();
        for hit in occurrences {
            let matched = String::from_utf16(&units[hit.start_offset..hit.end_offset]).unwrap();
            assert_eq!(
                range(hit.page_match_index, hit.start_offset, &matched),
                Some((hit.start_offset, hit.end_offset)),
                "{sample}"
            );
            checked += 1;
        }
        // A hit absent from the displayed text still has no paintable range.
        assert_eq!(range(0, 0, "\u{fffd}"), None);
    }
    assert!(checked >= 8, "{checked}");
}

#[test]
fn double_and_triple_clicks_select_a_word_and_a_line_and_select_all_spans_pages() {
    let mut text = layer::Layer::default();
    text.place([placed(1), placed(2)].into_iter());
    text.request(1, 1);
    text.receive(1, Some(layer::PageData::Text(inventory("mixed"))));
    text.request(2, 1);
    text.receive(2, Some(layer::PageData::Text(inventory("syriac"))));
    let word = inventory("mixed");
    let start = word.text().find("abc").unwrap();
    let offset = word.text()[..start].encode_utf16().count() + 1;
    assert_eq!(word.word_at(offset), (offset - 1, offset + 2));
    assert_eq!(word.line_at(offset), (0, word.end_offset()));
    let syriac = inventory("syriac");
    assert!(syriac.text().contains('\n'));
    let (line_start, line_end) = syriac.line_at(1);
    assert_eq!(line_start, 0);
    assert_eq!(
        &syriac.text()[..syriac.text().find('\n').unwrap()],
        syriac.select(line_start, line_end).unwrap().text
    );
    assert!(text.select_all());
    assert_eq!(
        text.copy_text(),
        format!(
            "{}\n{}",
            inventory("mixed").text(),
            inventory("syriac").text()
        )
    );
}
#[test]
fn a_named_destination_resolves_through_the_catalog_and_page_reference() {
    let mut text = linked_page(json!([
        {"subtype":"Link","id":"a","rect":[100,680,150,720],"dest":"anchor"}
    ]));
    assert_eq!(
        text.request(2, 1),
        Some(json!({"kind":"destination","name":"anchor"}))
    );
    text.receive(
        2,
        layer::PageData::decode(json!({
            "kind":"destination", "destination":[{"num":22,"gen":0},{"name":"XYZ"},null,560,null]
        })),
    );
    assert_eq!(
        text.request(3, 1),
        Some(json!({"kind":"pageIndex","ref":{"num":22,"gen":0}}))
    );
    text.receive(3, Some(layer::PageData::PageIndex(Some(5))));
    let Some(layer::LinkTarget::Page(6, at)) = text.target_at(pointer(110., 92.)) else {
        panic!("named destination did not resolve");
    };
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        user_unit: 1.,
        rotation: 0,
    };
    assert_eq!(at.fractions(page, 0)[1], Some(232. / 792.));
}

#[test]
fn links_only_offer_supported_urls_and_page_actions() {
    for (field, value, accepted) in [
        ("url", "  HTTP://Example.invalid:80/a b  ", true),
        ("url", "https://example.invalid", true),
        ("url", "mailto:test@example.invalid", true),
        ("url", "javascript:void(0)", false),
        ("url", "file:///forbidden.pdf", false),
        ("url", "relative.pdf", false),
        ("action", "FirstPage", true),
        ("action", "LastPage", true),
        ("action", "NextPage", true),
        ("action", "PrevPage", true),
        ("action", "Launch", false),
    ] {
        let text = linked_page(json!([
            {"subtype":"Link","id":"a","rect":[100,680,150,720],(field):value}
        ]));
        assert_eq!(
            text.target_at(pointer(110., 92.)).is_some(),
            accepted,
            "{value}"
        );
    }
}

#[test]
fn xyz_and_fit_h_keep_the_destination_coordinate_and_normalized_uri() {
    let page = crate::layout::PageBox {
        view_box: [30., 40., 630., 840.],
        user_unit: 1.,
        rotation: 0,
    };
    let text = linked_page(json!([
        {"subtype":"Link","id":"a","rect":[100,680,150,720],"dest":[1,{"name":"XYZ"},180,640,null]},
        {"subtype":"Link","id":"b","rect":[200,680,250,720],"dest":[3,{"name":"FitH"},440]},
        {"subtype":"Link","id":"c","rect":[300,680,350,720],"url":"  HTTP://EXAMPLE.INVALID:80/a b   "}
    ]));
    let Some(layer::LinkTarget::Page(2, xyz)) = text.target_at(pointer(110., 92.)) else {
        panic!()
    };
    let Some(layer::LinkTarget::Page(4, fit)) = text.target_at(pointer(210., 92.)) else {
        panic!()
    };
    let Some(layer::LinkTarget::External(url)) = text.target_at(pointer(310., 92.)) else {
        panic!()
    };
    assert_eq!(xyz.fractions(page, 0), [Some(0.25), Some(0.25)]);
    assert_eq!(xyz.fractions(page, 90), [Some(0.75), Some(0.25)]);
    assert_eq!(fit.fractions(page, 0), [None, Some(0.5)]);
    for kind in ["FitV", "FitBV"] {
        let dest = layer::Destination::bookmark(&json!({"kind":kind,"coordinates":[480]}));
        assert_eq!(dest.fractions(page, 0), [Some(0.75), None]);
        assert_eq!(dest.fractions(page, 270), [None, Some(0.25)]);
    }
    let rect =
        layer::Destination::bookmark(&json!({"kind":"FitR","coordinates":[330,240,630,640]}));
    assert_eq!(rect.fractions(page, 0), [Some(0.75), Some(0.25)]);
    assert_eq!(rect.fractions(page, 90), [Some(0.5), Some(0.5)]);
    assert_eq!(url.as_str(), "http://example.invalid/a%20b");
}

#[test]
fn tagged_role_mapping_matches_stable_struct_tree_layer() {
    use gpui::Role;
    use layer::structure::resolve_role;

    assert_eq!(resolve_role("Root", None, false), None);
    assert_eq!(resolve_role("", None, false), None);
    assert_eq!(resolve_role("Span", None, false), None);
    assert_eq!(resolve_role("Div", None, false), None);
    assert_eq!(resolve_role("Lbl", None, false), None);
    assert_eq!(resolve_role("LBody", None, false), None);
    assert_eq!(
        resolve_role("H1", None, false),
        Some((Role::Heading, Some(1)))
    );
    assert_eq!(
        resolve_role("H6", None, false),
        Some((Role::Heading, Some(6)))
    );
    assert_eq!(resolve_role("H", None, false), Some((Role::Heading, None)));
    assert_eq!(
        resolve_role("Title", None, false),
        Some((Role::Heading, Some(1)))
    );
    assert_eq!(
        resolve_role("Document", None, false),
        Some((Role::Document, None))
    );
    assert_eq!(
        resolve_role("DocumentFragment", None, false),
        Some((Role::Document, None))
    );
    assert_eq!(resolve_role("Part", None, false), Some((Role::Group, None)));
    assert_eq!(
        resolve_role("Index", None, false),
        Some((Role::Group, None))
    );
    assert_eq!(
        resolve_role("Art", None, false),
        Some((Role::Article, None))
    );
    assert_eq!(resolve_role("Sect", None, false), Some((Role::Group, None)));
    assert_eq!(resolve_role("Sect", None, true), Some((Role::Region, None)));
    assert_eq!(
        resolve_role("Aside", None, false),
        Some((Role::Complementary, None))
    );
    assert_eq!(
        resolve_role("BlockQuote", None, false),
        Some((Role::Blockquote, None))
    );
    assert_eq!(
        resolve_role("Caption", None, false),
        Some((Role::Caption, None))
    );
    assert_eq!(resolve_role("L", None, false), Some((Role::List, None)));
    assert_eq!(resolve_role("TOC", None, false), Some((Role::List, None)));
    assert_eq!(
        resolve_role("LI", None, false),
        Some((Role::ListItem, None))
    );
    assert_eq!(
        resolve_role("TOCI", None, false),
        Some((Role::ListItem, None))
    );
    assert_eq!(
        resolve_role("P", None, false),
        Some((Role::Paragraph, None))
    );
    assert_eq!(
        resolve_role("Table", None, false),
        Some((Role::Table, None))
    );
    assert_eq!(
        resolve_role("THead", None, false),
        Some((Role::RowGroup, None))
    );
    assert_eq!(
        resolve_role("TBody", None, false),
        Some((Role::RowGroup, None))
    );
    assert_eq!(
        resolve_role("TFoot", None, false),
        Some((Role::RowGroup, None))
    );
    assert_eq!(resolve_role("TR", None, false), Some((Role::Row, None)));
    assert_eq!(
        resolve_role("TH", None, false),
        Some((Role::ColumnHeader, None))
    );
    assert_eq!(
        resolve_role("TH", Some("Column"), false),
        Some((Role::ColumnHeader, None))
    );
    assert_eq!(
        resolve_role("TH", Some("Row"), false),
        Some((Role::RowHeader, None))
    );
    assert_eq!(
        resolve_role("TH", Some("row"), false),
        Some((Role::RowHeader, None))
    );
    assert_eq!(resolve_role("TD", None, false), Some((Role::Cell, None)));
    assert_eq!(resolve_role("Note", None, false), Some((Role::Note, None)));
    assert_eq!(
        resolve_role("FENote", None, false),
        Some((Role::Note, None))
    );
    assert_eq!(resolve_role("Code", None, false), Some((Role::Code, None)));
    assert_eq!(
        resolve_role("Em", None, false),
        Some((Role::Emphasis, None))
    );
    assert_eq!(
        resolve_role("Strong", None, false),
        Some((Role::Strong, None))
    );
    assert_eq!(resolve_role("Link", None, false), Some((Role::Link, None)));
    assert_eq!(
        resolve_role("Figure", None, false),
        Some((Role::Figure, None))
    );
    assert_eq!(
        resolve_role("Formula", None, false),
        Some((Role::Math, None))
    );
    assert_eq!(resolve_role("Form", None, false), Some((Role::Group, None)));
    assert_eq!(resolve_role("Form", None, true), Some((Role::Form, None)));
}

fn marked_inventory(entries: &[(&str, &str, f64, f64)]) -> Inventory {
    let mut items = Vec::with_capacity(entries.len() * 3);
    for &(mcid, text, x, y) in entries {
        items.push(json!({"type": "beginMarkedContentProps", "id": mcid}));
        items.push(json!({
            "str": text,
            "dir": "ltr",
            "transform": [12.0, 0.0, 0.0, 12.0, x, y],
            "width": (text.chars().count() as f64) * 6.0,
            "height": 12.0,
            "fontName": "f1",
            "spaceWidth": 4.0,
            "hasEOL": true
        }));
        items.push(json!({"type": "endMarkedContent"}));
    }
    Inventory::from_data(json!({
        "kind": "text",
        "content": {
            "items": items,
            "styles": {
                "f1": { "ascent": 0.8, "descent": -0.2, "charWidths": {} }
            }
        }
    }))
    .expect("marked inventory")
}

#[test]
fn a_mark_covers_the_words_under_it_in_text_order() {
    let page = marked_inventory(&[
        ("mc0", "Metric", 72.0, 660.0),
        ("mc1", "Value", 240.0, 660.0),
        ("mc2", "Revenue", 72.0, 635.0),
    ]);
    let words = |rects: &[[f64; 4]]| words_under(&page, rects);
    assert_eq!(words(&[[240., 655., 270., 675.]]), "Value");
    assert_eq!(
        words(&[[72., 630., 114., 650.], [72., 655., 270., 675.]]),
        "Metric Value Revenue"
    );
    assert_eq!(words(&[]), "");
    let broken = marked_inventory(&[("mc0", "of-", 72.0, 660.0), ("mc1", "fice", 72.0, 635.0)]);
    let both = [[72., 630., 270., 650.], [72., 655., 270., 675.]];
    assert_eq!(words_under(&broken, &both), "office");
}

fn words_under(text: &Inventory, rects: &[[f64; 4]]) -> String {
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        user_unit: 1.,
        rotation: 0,
    };
    let marks: Vec<_> = rects
        .iter()
        .map(|&rect| crate::pilot_edit::geometry::Rect::from_pdf(page, rect).unwrap())
        .collect();
    text.words_under(page, &marks)
}

struct A11yProbeView {
    remarks: Vec<layer::Remark>,
    layer: layer::Layer,
    actions: std::rc::Rc<std::cell::RefCell<Vec<layer::PageAction>>>,
    runs: std::rc::Rc<std::cell::RefCell<Vec<layer::PublishedRun>>>,
    selection: std::rc::Rc<std::cell::RefCell<Option<accesskit::TextSelection>>>,
}

impl A11yProbeView {
    fn new(
        layer: layer::Layer,
        actions: std::rc::Rc<std::cell::RefCell<Vec<layer::PageAction>>>,
    ) -> Self {
        Self {
            layer,
            actions,
            remarks: Vec::new(),
            runs: Default::default(),
            selection: Default::default(),
        }
    }
}

impl gpui::Render for A11yProbeView {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{InteractiveElement, Role, StatefulInteractiveElement, Styled, div};
        let layer = self.layer.clone();
        let actions = self.actions.clone();
        let remarks = self.remarks.clone();
        let runs = self.runs.clone();
        let selection = self.selection.clone();
        let strings = crate::shell::catalog::Strings::default();
        div()
            .id("probe-pages")
            .role(Role::Document)
            .aria_label("Pages")
            .size_full()
            .a11y_synthetic_children(move |builder| {
                let emitted = layer.accessible(
                    1,
                    1,
                    1.0,
                    crate::pilot_edit::NoteEdits {
                        remarks: remarks.clone(),
                        ..Default::default()
                    },
                    &strings,
                    &Default::default(),
                    builder,
                );
                *actions.borrow_mut() = emitted.0;
                *runs.borrow_mut() = emitted.1;
                *selection.borrow_mut() = builder.parent_node().text_selection().copied();
            })
    }
}

/// OCR of a tagged scan adds text that no tag names. A screen reader said nothing on such a page.
#[gpui::test]
fn text_and_links_that_no_tag_names_are_still_spoken(cx: &mut gpui::TestAppContext) {
    let figure = json!({"role": "Figure", "children": []});
    for children in [json!([]), json!([figure])] {
        let mut text = layer::Layer::default();
        text.place([placed(1)].into_iter());
        assert!(text.request(1, 1).is_some());
        let inventory = marked_inventory(&[("mc0", "Read by OCR", 72.0, 720.0)]);
        text.receive(1, Some(layer::PageData::Text(inventory)));
        assert_eq!(text.request(1, 1).unwrap()["kind"], "structure");
        text.receive(
            1,
            layer::PageData::decode(json!({
                "kind": "structure", "tree": {"role": "Root", "children": children}
            })),
        );
        assert_eq!(text.request(1, 1).unwrap()["kind"], "annotations");
        text.receive(
            1,
            layer::PageData::decode(json!({
                "kind": "annotations",
                "annotations": [
                    {"subtype": "Link", "id": "19R", "rect": [72, 395, 160, 415], "url": "https://example.invalid"}
                ]
            })),
        );
        let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view({
            let layer = text.clone();
            let actions = actions.clone();
            move |_, _| A11yProbeView::new(layer.clone(), actions.clone())
        });
        cx.simulate_accessibility_activation();
        let tree = cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
            window.debug_a11y_tree_json().expect("a11y tree")
        });
        assert!(tree.contains("Read by OCR"), "{tree}");
        assert_eq!(actions.borrow().len(), 1);
    }
}

/// NVDA asks for text once, when the focus comes, and reads from the caret. "Read all" said nothing:
/// the focus came before the text, and without a selection there was no caret.
#[gpui::test]
fn the_focus_waits_on_the_page_for_its_text_and_reading_starts_at_its_top(
    cx: &mut gpui::TestAppContext,
) {
    for ready in [false, true] {
        let mut text = layer::Layer::default();
        text.place([placed(1)].into_iter());
        assert!(text.request(1, 1).is_some());
        if ready {
            let inventory = marked_inventory(&[("mc0", "Read aloud", 72.0, 720.0)]);
            text.receive(1, Some(layer::PageData::Text(inventory)));
        }
        let view = A11yProbeView::new(text.clone(), Default::default());
        let (runs, caret) = (view.runs.clone(), view.selection.clone());
        let (_, cx) = cx.add_window_view(move |_, _| view);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
        assert_eq!(text.active_descendant.get().is_some(), !ready);
        let top = runs.borrow().first().map(|run| (run.id, 0));
        let caret = caret.borrow().map(|range| {
            assert_eq!(range.anchor, range.focus);
            (range.focus.node, range.focus.character_index)
        });
        assert_eq!(caret, top);
        assert_eq!(caret.is_some(), ready);
    }
}

/// The first page as a view reads it from the engine, and whether it has tags.
fn read_first_page(path: std::path::PathBuf) -> (layer::Layer, bool) {
    use crate::{engine::Reply, session::Session};
    use std::time::Duration;

    let revision = crate::engine::file_revision(&path).unwrap();
    let mut session = Session::open(path, revision).unwrap();
    while !matches!(
        session.next(Duration::from_secs(20)).unwrap().unwrap(),
        Reply::Opened
    ) {}
    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    let mut generation = 1;
    let mut tagged = false;
    while let Some(query) = text.request(generation, 1) {
        session.read_viewer_data(generation, query).unwrap();
        let data = loop {
            match session.next(Duration::from_secs(20)).unwrap().unwrap() {
                Reply::Data {
                    generation: answered,
                    data,
                    ..
                } if answered == generation => break data,
                _ => continue,
            }
        };
        let data = data.and_then(layer::PageData::decode);
        tagged |= matches!(&data, Some(layer::PageData::Structure(Some(_))));
        text.receive(generation, data);
        generation += 1;
    }
    let _ = session.close();
    (text, tagged)
}

#[test]
#[ignore = "needs evb-engine beside the test binary"]
fn the_whole_name_of_an_attached_file_in_the_text_is_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("names.pdf");
    // The engine reads \256 as the ligature "fi".
    let lines = [
        "02-Of\\256ce.mp4",
        "data.csv.",
        "old-data.csv",
        "data.csv.bak",
        "https://example.org/data.csv",
        "twice.txt",
        "notes.txt",
    ];
    let shown: String = lines.map(|line| format!("({line}) Tj T*\n")).concat();
    let stream = format!("BT /F1 12 Tf 30 TL 72 700 Td {shown} ET");
    write_minimal_pdf(
        &path,
        &[
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>"
                .to_owned(),
            format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            "<< /Type /Annot /Subtype /Link /Rect [70 515 130 535] /Dest [3 0 R /Fit] >>"
                .to_owned(),
        ],
    );
    let (mut text, _) = read_first_page(path);
    let on = |line: usize| pointer(80., 88. + 30. * line as f32);
    let targets = |text: &layer::Layer| -> Vec<_> {
        (0..lines.len())
            .map(|line| text.target_at(on(line)))
            .collect()
    };
    let page = Some(layer::LinkTarget::Page(1, Default::default()));
    assert_eq!(
        targets(&text),
        [None, None, None, None, None, None, page.clone()]
    );

    // The list comes after the text.
    let names = [
        "data.csv",
        "twice.txt",
        "02-Office.mp4",
        "twice.txt",
        "notes.txt",
    ];
    text.link_files(&names.map(|name| crate::output::attachments::Attachment {
        name: name.to_owned(),
        size: None,
        links: Vec::new(),
    }));
    let file = |at, name: &str| Some(layer::LinkTarget::Attachment(at, name.to_owned()));
    let office = file(2, "02-Office.mp4");
    let found = [
        office.clone(),
        file(0, "data.csv"),
        None,
        None,
        None,
        None,
        page,
    ];
    assert_eq!(targets(&text), found);

    text.begin(on(0), 1);
    let pressed = text.release(on(0)).expect("a click");
    assert_eq!(text.link_target(pressed), office);
    text.begin(on(0), 1);
    text.extend(pointer(110., 88.));
    assert_eq!(text.release(pointer(140., 88.)), None);
    assert!(text.copy_text().contains("ce"), "{}", text.copy_text());
}

/// The page is a tagged scan that names only its picture; the engine's own OCR writer fills it.
#[gpui::test]
#[ignore = "needs evb-engine beside the test binary"]
fn a_tagged_scan_that_ocr_has_filled_is_spoken(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let scan = dir.path().join("scan.pdf");
    let filled = dir.path().join("filled.pdf");
    let picture = "/Figure << /MCID 0 >> BDC 0.9 g 100 100 200 200 re f EMC";
    write_minimal_pdf(
        &scan,
        &[
            "<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 5 0 R >>"
                .to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /StructParents 0 >>"
                .to_owned(),
            format!(
                "<< /Length {} >>\nstream\n{picture}\nendstream",
                picture.len()
            ),
            "<< /Type /StructTreeRoot /K 6 0 R /ParentTree << /Nums [0 [6 0 R]] >> >>".to_owned(),
            "<< /Type /StructElem /S /Figure /P 5 0 R /Pg 3 0 R /K 0 >>".to_owned(),
        ],
    );
    let word = |text: &str, x: f64, space: bool| {
        json!({
            "text": text, "bbox": [x, 50.0, x + 60.0, 70.0], "direction": "ltr", "spaceAfter": space
        })
    };
    let layer = json!({
        "rasterWidthPx": 612.0, "rasterHeightPx": 792.0,
        "blocks": [{"lines": [{
            "bbox": [20.0, 50.0, 160.0, 70.0], "direction": "ltr",
            "words": [word("Read", 20.0, true), word("aloud", 100.0, false)]
        }]}]
    });
    crate::ocr::process_tests::with_layer(&scan, &layer, &filled);

    let (text, tagged) = read_first_page(filled);
    assert!(tagged, "OCR keeps the tags of the page");

    let (_, cx) = cx.add_window_view(move |_, _| A11yProbeView::new(text, Default::default()));
    cx.simulate_accessibility_activation();
    let tree = cx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
        window.debug_a11y_tree_json().expect("a11y tree")
    });
    assert!(tree.contains("Read") && tree.contains("aloud"), "{tree}");
}

#[gpui::test]
fn tagged_pdf_preserves_nested_tables_lists_and_containers_in_a11y_tree(
    cx: &mut gpui::TestAppContext,
) {
    let inv = marked_inventory(&[
        ("mc0", "Quarterly Report", 72.0, 720.0),
        ("mc1", "Metric", 72.0, 660.0),
        ("mc2", "Value", 240.0, 660.0),
        ("mc3", "Revenue", 72.0, 635.0),
        ("mc4", "42M", 240.0, 635.0),
        ("mc5", "1.", 72.0, 560.0),
        ("mc6", "First item", 96.0, 560.0),
        ("mc7", "2.", 72.0, 535.0),
        ("mc8", "Second item", 96.0, 535.0),
        ("mc9", "Quoted line", 72.0, 480.0),
        ("mc10", "Sidebar footnote", 72.0, 440.0),
        ("mc11", "Visit site", 72.0, 400.0),
        ("mc12", "Page header artifact", 72.0, 770.0),
    ]);

    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    assert!(text.request(1, 1).is_some());
    text.receive(1, Some(layer::PageData::Text(inv)));
    assert_eq!(text.request(1, 1).unwrap()["kind"], "structure");
    let tree = json!({
        "kind": "structure",
        "tree": {
            "role": "Root",
            "children": [{
                "role": "Document",
                "children": [
                    { "role": "Artifact", "children": [{ "type": "content", "id": "mc12" }] },
                    { "role": "Div", "children": [] },
                    { "role": "H1", "children": [{ "type": "content", "id": "mc0" }] },
                    {
                        "role": "Table",
                        "summary": "Quarterly metrics",
                        "children": [
                            {
                                "role": "THead",
                                "children": [{
                                    "role": "TR",
                                    "children": [
                                        { "role": "TH", "scope": "Column", "structId": "h-metric", "children": [{ "type": "content", "id": "mc1" }] },
                                        { "role": "TH", "scope": "Column", "structId": "h-value", "colSpan": 2, "children": [{ "type": "content", "id": "mc2" }] }
                                    ]
                                }]
                            },
                            {
                                "role": "TBody",
                                "children": [{
                                    "role": "TR",
                                    "children": [
                                        { "role": "TH", "scope": "Row", "rowSpan": 2, "short": "Rev", "children": [{ "type": "content", "id": "mc3" }] },
                                        { "role": "TD", "headers": ["h-value"], "children": [{ "type": "content", "id": "mc4" }] }
                                    ]
                                }]
                            }
                        ]
                    },
                    {
                        "role": "L",
                        "children": [
                            {
                                "role": "LI",
                                "children": [
                                    { "role": "Lbl", "children": [{ "type": "content", "id": "mc5" }] },
                                    { "role": "LBody", "children": [{ "type": "content", "id": "mc6" }] }
                                ]
                            },
                            {
                                "role": "LI",
                                "children": [
                                    { "role": "Lbl", "children": [{ "type": "content", "id": "mc7" }] },
                                    { "role": "LBody", "children": [{ "type": "content", "id": "mc8" }] }
                                ]
                            }
                        ]
                    },
                    { "role": "BlockQuote", "children": [{ "role": "P", "children": [{ "type": "content", "id": "mc9" }] }] },
                    {
                        "role": "Sect",
                        "alt": "Notes",
                        "children": [{
                            "role": "Aside",
                            "children": [{ "role": "Note", "children": [{ "type": "content", "id": "mc10" }] }]
                        }]
                    },
                    { "role": "Figure", "alt": "Sales chart", "bbox": [72.0, 200.0, 300.0, 350.0], "children": [] },
                    {
                        "role": "Link",
                        "children": [
                            { "type": "content", "id": "mc11" },
                            { "type": "annotation", "id": "19R" }
                        ]
                    }
                ]
            }]
        }
    });
    text.receive(1, layer::PageData::decode(tree));
    assert_eq!(text.request(1, 1).unwrap()["kind"], "annotations");
    text.receive(
        1,
        layer::PageData::decode(json!({
            "kind": "annotations",
            "annotations": [
                {"subtype": "Link", "id": "19R", "rect": [72, 395, 160, 415], "url": "https://user:secret@example.invalid"}
            ]
        })),
    );
    assert!(text.select_all());

    let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let (_, cx) = cx.add_window_view({
        let layer = text.clone();
        let actions = actions.clone();
        move |_, _| A11yProbeView::new(layer.clone(), actions.clone())
    });
    cx.simulate_accessibility_activation();
    let json_text = cx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
        window.debug_a11y_tree_json().expect("a11y tree")
    });
    assert_eq!(actions.borrow().len(), 1, "link action should be emitted");

    let tree: Value = serde_json::from_str(&json_text).unwrap();
    let nodes = tree["nodes"].as_object().unwrap();

    // Every non-root node must have exactly one parent (no flattened duplicates).
    let mut parent_count: HashMap<&str, usize> = HashMap::new();
    for node in nodes.values() {
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for child in children {
                *parent_count.entry(child.as_str().unwrap()).or_default() += 1;
            }
        }
    }
    for (id, &count) in &parent_count {
        assert_eq!(count, 1, "node {id} referenced by {count} parents");
    }

    let find_role = |role: &str| -> Vec<(&String, &Value)> {
        nodes
            .iter()
            .filter(|(_, n)| n["aria"]["role"].as_str() == Some(role))
            .collect()
    };
    let child_roles = |node: &Value| -> Vec<String> {
        node.get("children")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|cid| {
                nodes[cid.as_str().unwrap()]["aria"]["role"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    };

    // Artifact must be omitted completely.
    assert!(!json_text.contains("Page header artifact"));
    // AccessKit counts heading levels from zero.
    assert_eq!(find_role("Heading")[0].1["aria"]["level"], 0);

    // The page holds the PDF Document node directly (not flattened cells).
    let (_, pages_doc) = nodes
        .iter()
        .find(|(_, n)| n["aria"]["label"].as_str() == Some("Pages"))
        .expect("Pages container");
    assert_eq!(child_roles(pages_doc), vec!["Group"]);
    let page = &nodes[pages_doc["children"][0].as_str().unwrap()];
    assert_eq!(
        page["aria"]["label"].as_str(),
        Some("Page \u{2068}1\u{2069}")
    );
    assert_eq!(child_roles(page), vec!["Document"]);

    let doc_id = page["children"][0].as_str().unwrap();
    let pdf_doc = &nodes[doc_id];
    assert_eq!(
        child_roles(pdf_doc),
        vec![
            "Heading",
            "Table",
            "List",
            "Blockquote",
            "Region",
            "Figure",
            "Link"
        ]
    );

    // Table -> RowGroup (THead/TBody) -> Row -> ColumnHeader / RowHeader / Cell.
    let (_, table) = find_role("Table")[0];
    assert_eq!(
        table["aria"]["description"].as_str(),
        Some("Quarterly metrics")
    );
    assert_eq!(child_roles(table), vec!["RowGroup", "RowGroup"]);

    let thead = &nodes[table["children"][0].as_str().unwrap()];
    let tbody = &nodes[table["children"][1].as_str().unwrap()];
    assert_eq!(child_roles(thead), vec!["Row"]);
    assert_eq!(child_roles(tbody), vec!["Row"]);

    let head_row = &nodes[thead["children"][0].as_str().unwrap()];
    assert_eq!(child_roles(head_row), vec!["ColumnHeader", "ColumnHeader"]);
    let th_metric = &nodes[head_row["children"][0].as_str().unwrap()];
    let th_value = &nodes[head_row["children"][1].as_str().unwrap()];
    assert_eq!(th_metric["aria"]["label"].as_str(), Some("Metric"));
    assert_eq!(th_value["aria"]["label"].as_str(), Some("Value"));

    let body_row = &nodes[tbody["children"][0].as_str().unwrap()];
    assert_eq!(child_roles(body_row), vec!["RowHeader", "Cell"]);
    let th_rev = &nodes[body_row["children"][0].as_str().unwrap()];
    let td_rev = &nodes[body_row["children"][1].as_str().unwrap()];
    assert_eq!(th_rev["aria"]["label"].as_str(), Some("Revenue"));
    assert_eq!(td_rev["aria"]["label"].as_str(), Some("42M"));
    assert_eq!(child_roles(td_rev), vec!["TextRun"]);

    // List -> ListItem with transparent Lbl/LBody text preserved.
    let (_, list) = find_role("List")[0];
    assert_eq!(child_roles(list), vec!["ListItem", "ListItem"]);
    let li1 = &nodes[list["children"][0].as_str().unwrap()];
    let li2 = &nodes[list["children"][1].as_str().unwrap()];
    assert_eq!(li1["aria"]["label"].as_str(), Some("1. First item"));
    assert_eq!(li2["aria"]["label"].as_str(), Some("2. Second item"));

    // Other containers: Blockquote -> Paragraph, Region -> Complementary -> Note, Figure, Link.
    let (_, quote) = find_role("Blockquote")[0];
    assert_eq!(child_roles(quote), vec!["Paragraph"]);
    let (_, region) = find_role("Region")[0];
    assert_eq!(region["aria"]["label"].as_str(), Some("Notes"));
    assert_eq!(child_roles(region), vec!["Complementary"]);
    let (_, figure) = find_role("Figure")[0];
    assert_eq!(figure["aria"]["label"].as_str(), Some("Sales chart"));
    let (_, link) = find_role("Link")[0];
    assert_eq!(link["aria"]["label"].as_str(), Some("Visit site"));
    assert_eq!(
        link["aria"]["description"],
        "https://\u{2026}@example.invalid/"
    );
    assert!(!json_text.contains("user:secret"));
    assert!(
        link["aria"]["on_action"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "Click")
    );
}

#[gpui::test]
fn untagged_and_very_long_tagged_pages_stay_fast_and_bounded(cx: &mut gpui::TestAppContext) {
    use std::time::Instant;

    // 1. Untagged page with 2,500 lines stays fast and emits flat TextRuns.
    let untagged_entries: Vec<(String, String, f64, f64)> = (0..2500)
        .map(|i| {
            (
                format!("u{i}"),
                format!("Line {i}"),
                72.0,
                760.0 - (i as f64) * 0.25,
            )
        })
        .collect();
    let untagged_refs: Vec<(&str, &str, f64, f64)> = untagged_entries
        .iter()
        .map(|(id, text, x, y)| (id.as_str(), text.as_str(), *x, *y))
        .collect();
    let untagged_inv = marked_inventory(&untagged_refs);
    let mut untagged = layer::Layer::default();
    untagged.place([placed(1)].into_iter());
    assert!(untagged.request(1, 1).is_some());
    untagged.receive(1, Some(layer::PageData::Text(untagged_inv)));
    assert_eq!(untagged.request(1, 1).unwrap()["kind"], "structure");
    untagged.receive(1, Some(layer::PageData::Structure(None)));

    // 2. Very long tagged page: 2,500-row x 4-col table (10,000 cells, 12,500+ struct nodes).
    let tagged_entries: Vec<(String, String, f64, f64)> = (0..10_000)
        .map(|i| {
            (
                format!("mc{i}"),
                format!("C{i}"),
                72.0 + ((i % 4) as f64) * 100.0,
                760.0 - ((i / 4) as f64) * 0.25,
            )
        })
        .collect();
    let tagged_refs: Vec<(&str, &str, f64, f64)> = tagged_entries
        .iter()
        .map(|(id, text, x, y)| (id.as_str(), text.as_str(), *x, *y))
        .collect();
    let tagged_inv = marked_inventory(&tagged_refs);

    let mut rows = Vec::with_capacity(2500);
    for r in 0..2500 {
        let base = r * 4;
        rows.push(json!({
            "role": "TR",
            "children": [
                {"role": "TD", "children": [{"type": "content", "id": format!("mc{}", base)}]},
                {"role": "TD", "children": [{"type": "content", "id": format!("mc{}", base + 1)}]},
                {"role": "TD", "children": [{"type": "content", "id": format!("mc{}", base + 2)}]},
                {"role": "TD", "children": [{"type": "content", "id": format!("mc{}", base + 3)}]},
            ]
        }));
    }
    let big_tree = json!({
        "kind": "structure",
        "tree": {
            "role": "Document",
            "children": [{
                "role": "Table",
                "children": [{
                    "role": "TBody",
                    "children": rows
                }]
            }]
        }
    });

    let mut tagged = layer::Layer::default();
    tagged.place([placed(1)].into_iter());
    assert!(tagged.request(1, 1).is_some());
    tagged.receive(1, Some(layer::PageData::Text(tagged_inv)));
    assert_eq!(tagged.request(1, 1).unwrap()["kind"], "structure");
    let build_start = Instant::now();
    tagged.receive(1, layer::PageData::decode(big_tree));
    let build_elapsed = build_start.elapsed();
    assert!(
        build_elapsed.as_millis() < 2_000,
        "10,000-cell tagged plan build took {build_elapsed:?}"
    );

    // 3. Deeply nested structure tree (200 levels) must stop cleanly at MAX_STRUCT_TREE_DEPTH.
    let mut deep = json!({"role": "P", "children": [{"type": "content", "id": "mc0"}]});
    for _ in 0..200 {
        deep = json!({"role": "Sect", "children": [deep]});
    }
    let deep_inv = marked_inventory(&[("mc0", "Deep", 72.0, 720.0)]);
    let mut deep_layer = layer::Layer::default();
    deep_layer.place([placed(1)].into_iter());
    assert!(deep_layer.request(1, 1).is_some());
    deep_layer.receive(1, Some(layer::PageData::Text(deep_inv)));
    assert_eq!(deep_layer.request(1, 1).unwrap()["kind"], "structure");
    deep_layer.receive(
        1,
        layer::PageData::decode(json!({"kind": "structure", "tree": deep})),
    );

    // Render both untagged and big tagged trees and verify bounded counts + intact nesting.
    let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let (view, cx) = cx.add_window_view({
        let layer = untagged.clone();
        let actions = actions.clone();
        move |_, _| A11yProbeView::new(layer.clone(), actions.clone())
    });
    cx.simulate_accessibility_activation();
    let untagged_start = Instant::now();
    let untagged_json = cx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
        window.debug_a11y_tree_json().expect("untagged tree")
    });
    let untagged_elapsed = untagged_start.elapsed();
    assert!(untagged_json.contains("Line 0"));

    view.update(cx, |probe, cx| {
        probe.layer = tagged.clone();
        cx.notify();
    });
    let tagged_start = Instant::now();
    let tagged_json = cx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
        window.debug_a11y_tree_json().expect("tagged tree")
    });
    let tagged_elapsed = tagged_start.elapsed();
    let parsed: Value = serde_json::from_str(&tagged_json).unwrap();
    let nodes = parsed["nodes"].as_object().unwrap();
    // All 10,000 cells + 2,500 rows + 10,000 text runs survive (well past the old 4,096 ceiling).
    let cell_count = nodes
        .values()
        .filter(|n| n["aria"]["role"] == "Cell")
        .count();
    assert_eq!(
        cell_count, 10_000,
        "all 10,000 tagged table cells must survive under MAX_ELEMENTS = 100,000"
    );
    assert!(
        nodes.len() <= layer::MAX_ELEMENTS + 10,
        "very long tagged page exceeded node budget: {}",
        nodes.len()
    );
    assert!(nodes.values().any(|n| n["aria"]["role"] == "Table"));
    assert!(nodes.values().any(|n| n["aria"]["role"] == "RowGroup"));
    assert!(nodes.values().any(|n| n["aria"]["role"] == "Row"));
    assert!(nodes.values().any(|n| n["aria"]["role"] == "Cell"));
    // Every emitted child has exactly one parent (no orphans/duplicates).
    let mut parents: HashMap<&str, usize> = HashMap::new();
    for node in nodes.values() {
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for child in children {
                *parents.entry(child.as_str().unwrap()).or_default() += 1;
            }
        }
    }
    for (id, &count) in &parents {
        assert_eq!(count, 1, "tree node {id} has {count} parents");
    }
    assert!(
        tagged_elapsed.as_millis() < 5_000 && untagged_elapsed.as_millis() < 2_000,
        "frame emit too slow: untagged={untagged_elapsed:?} tagged={tagged_elapsed:?}"
    );

    // 4. Verify 100,000-element cap directly on a 60,000-cell (120,000+ node) table:
    // truncates cleanly at MAX_ELEMENTS with Table -> RowGroup -> Row -> Cell intact.
    let huge_entries: Vec<(String, String, f64, f64)> = (0..60_000)
        .map(|i| (format!("h{i}"), format!("V{i}"), 72.0, 760.0))
        .collect();
    let huge_refs: Vec<(&str, &str, f64, f64)> = huge_entries
        .iter()
        .map(|(id, text, x, y)| (id.as_str(), text.as_str(), *x, *y))
        .collect();
    let huge_inv = marked_inventory(&huge_refs);
    let mut huge_rows = Vec::with_capacity(15_000);
    for r in 0..15_000 {
        let base = r * 4;
        huge_rows.push(json!({
            "role": "TR",
            "children": [
                {"role": "TD", "children": [{"type": "content", "id": format!("h{}", base)}]},
                {"role": "TD", "children": [{"type": "content", "id": format!("h{}", base + 1)}]},
                {"role": "TD", "children": [{"type": "content", "id": format!("h{}", base + 2)}]},
                {"role": "TD", "children": [{"type": "content", "id": format!("h{}", base + 3)}]},
            ]
        }));
    }
    let huge_tree: layer::Element = serde_json::from_value(json!({
        "role": "Document",
        "children": [{
            "role": "Table",
            "children": [{
                "role": "TBody",
                "children": huge_rows
            }]
        }]
    }))
    .unwrap();
    let huge_start = Instant::now();
    let huge_plan = layer::structure::TaggedPlan::build(1, &huge_inv, &huge_tree, &[]);
    let huge_elapsed = huge_start.elapsed();
    assert!(
        huge_plan.node_count() <= layer::MAX_ELEMENTS,
        "huge tagged plan exceeded MAX_ELEMENTS: {}",
        huge_plan.node_count()
    );
    assert!(
        huge_plan.node_count() > 50_000,
        "huge tagged plan should emit well past 4,096 nodes, got {}",
        huge_plan.node_count()
    );
    assert!(huge_plan.has_role(gpui::Role::Table));
    assert!(huge_plan.has_role(gpui::Role::RowGroup));
    assert!(huge_plan.has_role(gpui::Role::Row));
    assert!(huge_plan.has_role(gpui::Role::Cell));
    assert!(
        huge_elapsed.as_millis() < 5_000,
        "120k-node tagged plan build took {huge_elapsed:?}"
    );
}

#[test]
fn links_past_256_stay_clickable_and_notes_budget_never_drops_links_or_pagination() {
    let mut text = layer::Layer::default();
    text.read_notes = true;
    text.place([placed(1)].into_iter());
    assert!(text.request(1, 1).is_some());
    text.receive(1, Some(layer::PageData::Text(inventory("mixed"))));
    assert_eq!(text.request(1, 1).unwrap()["kind"], "annotations");

    // Batch 1: an oversized >32 MiB note followed by a small note and 200 links, with nextIndex.
    let mut batch1 = Vec::new();
    batch1.push(json!({
        "subtype": "FreeText",
        "id": "huge-note",
        "rect": [10, 10, 100, 30],
        "contentsObj": {"str": "x".repeat(layer::NOTE_BYTES + 1024)}
    }));
    batch1.push(json!({
        "subtype": "FreeText",
        "id": "small-note",
        "rect": [10, 40, 100, 60],
        "contentsObj": {"str": "kept after huge note"}
    }));
    for i in 0..200usize {
        let y = 780.0 - (i as f64) * 1.5;
        batch1.push(json!({
            "subtype": "Link",
            "id": format!("L{i}"),
            "rect": [10.0, y - 1.0, 50.0, y],
            "url": format!("https://example.invalid/link-{i}")
        }));
    }
    text.receive(
        1,
        layer::PageData::decode(json!({
            "kind": "annotations",
            "nextIndex": 202,
            "annotations": batch1
        })),
    );
    // Pagination must continue despite the skipped oversized note.
    let next_req = text.request(1, 1).expect("second annotation batch");
    assert_eq!(next_req["kind"], "annotations");
    assert_eq!(next_req["startIndex"], 202);

    // Batch 2: 200 more links (total 400 links, well past 256).
    let mut batch2 = Vec::new();
    for i in 200..400usize {
        let y = 780.0 - (i as f64) * 1.5;
        batch2.push(json!({
            "subtype": "Link",
            "id": format!("L{i}"),
            "rect": [10.0, y - 1.0, 50.0, y],
            "url": format!("https://example.invalid/link-{i}")
        }));
    }
    text.receive(
        1,
        layer::PageData::decode(json!({
            "kind": "annotations",
            "annotations": batch2
        })),
    );
    assert!(text.note_bytes() > 0 && text.note_bytes() <= layer::NOTE_BYTES);
    assert!(text.link_bytes() > 0 && text.link_bytes() <= layer::LINK_BYTES);

    // Link #1, Link #257 (index 256), and Link #400 (index 399) must all resolve on hit-test.
    for idx in [0usize, 256, 399] {
        let pdf_y = 780.0 - (idx as f32) * 1.5 - 0.5;
        let win_y = 792.0 - pdf_y;
        let Some(layer::LinkTarget::External(url)) = text.target_at(pointer(20.0, win_y)) else {
            panic!("link #{idx} was dropped or unclickable");
        };
        assert_eq!(url.as_str(), format!("https://example.invalid/link-{idx}"));
    }
}

#[test]
fn dense_visible_page_evicts_offscreen_retained_text_instead_of_becoming_unselectable() {
    let mut text = layer::Layer::default();
    // Place and load page 1 (~12 MiB) and page 2, start a selection spanning pages 1..=3.
    let mut p1 = inventory("emoji");
    p1.text.reserve(12 << 20);
    text.place([placed(1)].into_iter());
    assert!(text.request(1, 1).is_some());
    text.receive(1, Some(layer::PageData::Text(p1)));
    assert_eq!(text.status(1), layer::TextStatus::Ready);
    text.begin(pointer(110., 92.), 1);
    text.end();

    // Move viewport to page 2 (page 1 moves to `retained`), load a dense 24 MiB visible page 2.
    text.place([placed(2)].into_iter());
    let mut p2 = inventory("emoji");
    p2.text.reserve(24 << 20);
    assert_eq!(text.request(2, 2), Some(text_query(2)));
    text.receive(2, Some(layer::PageData::Text(p2)));
    // Page 2 must stay selectable (evicting off-screen retained page 1 instead of becoming Unavailable).
    assert_eq!(text.status(2), layer::TextStatus::Ready);
    assert!(
        text.text_bytes() <= layer::MAX_SINGLE_PAGE_TEXT_BYTES,
        "text bytes should stay bounded"
    );

    // Shift-click on page 2: page 1 was evicted/deferred so Copy uses portioned streaming, not silent drop.
    text.shift_click(pointer(130., 92. + 812.));
    text.end();
    assert!(text.has_selection());
    match text.copy_plan() {
        layer::CopyPlan::Portioned(req) => {
            assert_eq!(req.first_page, 1);
            assert_eq!(req.last_page, 2);
            assert!(req.last_text.is_some());
        }
        other => panic!("expected portioned copy after evicting page 1, got {other:?}"),
    }
}

#[test]
fn page_level_evidence_warns_only_when_copying_the_whole_single_page() {
    let mut text = page_with_unreadable_text();
    text.begin(pointer(110., 92.), 1);
    text.extend(pointer(130., 92.));
    text.end();
    let layer::CopyPlan::Immediate(part) = text.copy_plan() else {
        panic!("expected resident selection")
    };
    assert_eq!(part.text, "😀");
    assert_eq!(part.problems.count, 0);
    assert!(text.select_all_document(1));
    let layer::CopyPlan::Immediate(all) = text.copy_plan() else {
        panic!("expected resident page")
    };
    assert_eq!(all.text, "A😀");
    assert_eq!(all.problems.count, 1);
}

#[test]
fn selections_keep_pointed_words_and_only_one_coincident_layer() {
    let corpus: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/search-text.json")).unwrap();
    for (file, expected) in [("saved-rtl-ocr.pdf", "הַקְדְשָה וְהַטְהֶרֶה"), ("joining.pdf", "")]
    {
        let page = corpus["pages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["page"] == 2 && p["name"].as_str().unwrap().ends_with(file))
            .unwrap();
        let mut reply: Value = serde_json::from_str(page["line"].as_str().unwrap()).unwrap();
        let data = reply[1].take();
        let expected = if expected.is_empty() {
            data["content"]["items"][0]["str"].as_str().unwrap()
        } else {
            expected
        };
        assert_eq!(copy::whole_page(&data).unwrap().text, expected);
        let mut inventory = Inventory::from_data(data.clone()).unwrap();
        inventory.index_search([0., 0., 1836., 2376.]);
        assert_eq!(inventory.text(), expected);
        if file == "saved-rtl-ocr.pdf" {
            let syllables = drag(&inventory, [642., 775.], [594., 775.]);
            assert_eq!(syllables.text, "הַקְ");
            assert_eq!(inventory.searchable_span(&syllables), ("הַקְ", 0));
            assert_eq!(syllables.quads.len(), 2);
            assert!((syllables.quads[1][4] - 591.2).abs() < 0.1);
            let (a, b) = inventory.word_at(inventory.letter_at([605., 775.]).unwrap());
            assert_eq!(inventory.select(a, b).unwrap().text, "הַקְדְשָה");
            let spoken: String = inventory
                .text_nodes(placed(1).matrix, 1., accesskit::Rect::ZERO, 128)
                .iter()
                .map(|(_, node)| node.value().unwrap())
                .collect();
            assert_eq!(spoken, expected);

            // A preceding Latin word leaves its space on the first mirrored item.
            let mut mixed = data.clone();
            let items = mixed["content"]["items"].as_array_mut().unwrap();
            items[0]["str"] = json!("ַה ");
            items.insert(
                0,
                json!({"str":"Report", "dir":"ltr", "transform":[42,0,0,42,190,757],
                "width":126, "height":42, "hasEOL":false}),
            );
            let mut mixed = Inventory::from_data(mixed).unwrap();
            mixed.index_search([0., 0., 1836., 2376.]);
            assert_eq!(mixed.text(), format!("Report {expected}"));
            let first = drag(&mixed, [642., 775.], [594., 775.]);
            assert_eq!(first.text, "הַקְ");
            assert_eq!(mixed.searchable_span(&first), ("הַקְ", 7));
        } else {
            assert_eq!(inventory.search.as_ref().unwrap().text, expected);
            let selected = inventory.select(0, inventory.end_offset()).unwrap();
            assert_eq!(inventory.searchable_span(&selected), (expected, 0));
            let quads = selected.quads;
            let hit = hit_with_context(expected, 0, 0, expected);
            assert_eq!(inventory.markup_quads(&hit).unwrap(), quads);
        }
        let mut layer = page_of(inventory, json!([]));
        assert!(layer.select_all_document(1));
        let layer::CopyPlan::Immediate(outcome) = layer.copy_plan() else {
            panic!("resident page")
        };
        assert_eq!(outcome.text, expected);
    }
}

#[test]
fn copy_evidence_survives_inventory_and_search_projection() {
    use crate::search::text::{PageText, ViewBox, page_text};
    for (key, value) in [
        ("hasUncountedText", json!(true)),
        ("unmappedGlyphs", json!(2)),
        ("hasUnsupportedActualText", json!(true)),
        ("hasUnmappedText", json!(true)),
        ("unmappedGlyphs", json!(0)),
    ] {
        let mut data = corpus()["emoji"].take();
        data["content"][key] = value.clone();
        let expected = value != 0;
        let page = Inventory::from_data(data).unwrap();
        assert_eq!(page.incomplete(), expected, "{key}");
        let PageText::Text { incomplete, .. } = page_text(
            page.content.as_deref(),
            ViewBox::from_view([0., 0., 612., 792.]),
        ) else {
            panic!("readable text lost for {key}")
        };
        assert_eq!(incomplete, expected, "{key}");
    }
}

#[test]
fn copy_skips_the_untouched_edge_even_with_a_cold_middle_page() {
    let mut text = layer::Layer::default();
    text.place([placed(1), placed(3)].into_iter());
    for page in [1, 3] {
        assert_eq!(
            text.request(page as u64, page),
            Some(text_query(page as u32))
        );
        text.receive(page as u64, Some(layer::PageData::Text(inventory("emoji"))));
    }
    text.begin(pointer(101., 92.), 1);
    assert!(text.extend(pointer(101., 92. + 2. * 812.)));
    text.end();
    let layer::CopyPlan::Portioned(req) = text.copy_plan() else {
        panic!("expected streaming")
    };
    assert_eq!(req.last_page, 2);
    assert_eq!(req.last_offset, None);
}

fn complete(text: impl Into<String>) -> copy::CopyPage {
    copy::CopyPage {
        text: text.into(),
        incomplete: false,
    }
}

#[test]
fn copy_in_portions_streams_2000_pages_without_double_buffering_and_reports_failures() {
    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    assert!(text.request(1, 1).is_some());
    text.receive(1, Some(layer::PageData::Text(inventory("emoji"))));

    // Select All on a 2,000-page document must NOT retain 2,000 pages in memory.
    let before_bytes = text.text_bytes();
    assert!(text.select_all_document(2_000));
    assert!(text.has_selection());
    assert_eq!(text.text_bytes(), before_bytes);
    // It must not spam 2,000 background text reads while idle.
    assert_eq!(text.request(2, 1).unwrap()["kind"], "structure");

    let layer::CopyPlan::Portioned(req) = text.copy_plan() else {
        panic!("2,000-page select_all must plan a portioned copy");
    };
    assert_eq!(req.first_page, 1);
    assert_eq!(req.last_page, 2_000);
    assert_eq!(
        req.first_text.as_ref().map(|p| p.text.as_str()),
        Some("A😀")
    );

    let mut chunk_sizes = Vec::new();
    let outcome = copy::copy_in_portions(&req, false, copy::MAX_COPY_BYTES, |chunk, emit| {
        let mut count = 0;
        for p in chunk {
            count += 1;
            emit(p, Ok(complete(format!("Page {p}"))));
        }
        assert!((1..=copy::COPY_PORTION_PAGES).contains(&count));
        chunk_sizes.push(count);
        Ok(())
    })
    .unwrap();
    assert_eq!(outcome.total_pages, 2_000);
    assert_eq!(outcome.problems.count, 0);
    assert!(!outcome.truncated);
    assert!(chunk_sizes.len() >= 31);
    assert!(outcome.text.starts_with("A😀\nPage 2\n"));
    assert!(outcome.text.ends_with("\nPage 2000"));

    // Partial failure reporting: failed pages are counted and remaining pages still copy.
    let partial = copy::copy_in_portions(&req, false, copy::MAX_COPY_BYTES, |chunk, emit| {
        for p in chunk {
            if p == 500 || p == 1500 {
                emit(p, Err(format!("page {p} unreadable")));
            } else {
                emit(p, Ok(complete(format!("P{p}"))));
            }
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(partial.total_pages - partial.problems.count, 1_998);
    assert_eq!(partial.problems.count, 2);
    assert_eq!(partial.problems.runs, [(500, 500), (1500, 1500)]);
    assert!(!partial.truncated);

    // Tight byte ceiling sets `truncated = true` instead of silently losing text.
    let mut requested = Vec::new();
    let truncated = copy::copy_in_portions(&req, false, 64, |chunk, emit| {
        for p in chunk {
            requested.push(p);
            emit(p, Ok(complete(format!("Page {p} body text"))));
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(requested, [2, 3, 4, 5]);
    assert!(truncated.truncated);
    assert!(truncated.text.len() <= 64);
}

#[test]
fn copy_full_buffer_never_pulls_another_page() {
    for (pages, cap, first, last, expected, shortened) in [
        (3, 5, None, None, 3, false),     // The final byte fits.
        (80, 127, None, None, 64, true),  // The next portion starts full.
        (80, 3, None, None, 2, true),     // Inside one portion.
        (3, 1, Some("X"), None, 0, true), // The resident first page fills it.
        (2, 1, None, Some(""), 1, false), // An empty resident tail still fits.
        (2, 1, None, Some("Y"), 1, true), // A nonempty resident tail does not.
        (2, 3, Some("X"), Some("Y"), 0, false),
    ] {
        let request = copy::CopyRequest {
            first_page: 1,
            first_offset: 0,
            last_page: pages,
            last_offset: None,
            first_text: first.map(complete),
            last_text: last.map(complete),
        };
        let mut requests = 0;
        let result = copy::copy_in_portions(&request, false, cap, |pages, emit| {
            for page in pages {
                requests += 1;
                emit(page, Ok(complete("X")));
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(requests, expected);
        assert_eq!(result.text.len(), cap);
        assert_eq!(result.truncated, shortened);
    }
}

#[test]
#[ignore = "needs evb-engine beside the test binary"]
fn real_engine_proves_links_past_256_and_portioned_multipage_copy() {
    use crate::{engine::Reply, session::Session};
    use std::{fs, time::Duration};

    let dir =
        std::env::temp_dir().join(format!("evb-selection-real-engine-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // 1. Build a 1-page PDF with 300 Link annotations and read through real evb-engine.
    let links_pdf = dir.join("links-300.pdf");
    {
        let mut objs: Vec<String> = Vec::new();
        objs.push("<< /Type /Catalog /Pages 2 0 R >>".into());
        objs.push("<< /Type /Pages /Kids [4 0 R] /Count 1 >>".into());
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
        let annot_refs: String = (0..300)
            .map(|i| format!("{} 0 R", 6 + i))
            .collect::<Vec<_>>()
            .join(" ");
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R /Annots [{annot_refs}] >>"
        ));
        let stream = "BT /F1 12 Tf 72 750 Td (Links page) Tj ET";
        objs.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
        for i in 0..300usize {
            let y = 780.0 - (i as f64) * 2.0;
            objs.push(format!(
                "<< /Type /Annot /Subtype /Link /Rect [10 {:.1} 60 {:.1}] /A << /S /URI /URI (https://example.invalid/p/{i}) >> >>",
                y - 1.5,
                y
            ));
        }
        write_minimal_pdf(&links_pdf, &objs);
    }

    let rev = crate::engine::file_revision(&links_pdf).unwrap();
    let mut session = Session::open(links_pdf.clone(), rev).unwrap();
    loop {
        match session.next(Duration::from_secs(20)).unwrap().unwrap() {
            Reply::Opened => break,
            _ => continue,
        }
    }
    let mut layer = layer::Layer::default();
    layer.place([placed(1)].into_iter());
    let mut req_gen = 1u64;
    while let Some(query) = layer.request(req_gen, 1) {
        session.read_viewer_data(req_gen, query).unwrap();
        let data = loop {
            match session.next(Duration::from_secs(20)).unwrap().unwrap() {
                Reply::Data {
                    generation, data, ..
                } if generation == req_gen => break data,
                _ => continue,
            }
        };
        let decoded = data.and_then(layer::PageData::decode);
        layer.receive(req_gen, decoded);
        req_gen += 1;
    }
    let _ = session.close();
    for idx in [0usize, 256, 299] {
        let pdf_y = 780.0 - (idx as f32) * 2.0 - 0.75;
        let win_y = 792.0 - pdf_y;
        let Some(layer::LinkTarget::External(url)) = layer.target_at(pointer(25.0, win_y)) else {
            panic!("real engine link #{idx} missing or unclickable");
        };
        assert_eq!(url.as_str(), format!("https://example.invalid/p/{idx}"));
    }

    // 2. Build a real 2,000-page PDF and copy all 2,000 pages in portions through real evb-engine.
    let book_pdf = dir.join("book-2000.pdf");
    {
        let pages = 2_000usize;
        let mut objs: Vec<String> = Vec::with_capacity(3 + pages * 2);
        objs.push("<< /Type /Catalog /Pages 2 0 R >>".into());
        let kids: String = (0..pages)
            .map(|i| format!("{} 0 R", 4 + i * 2))
            .collect::<Vec<_>>()
            .join(" ");
        objs.push(format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>"));
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
        for i in 0..pages {
            let page_obj = 4 + i * 2;
            let content_obj = page_obj + 1;
            let stream = format!("BT /F1 12 Tf 72 720 Td (Book page {}) Tj ET", i + 1);
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj} 0 R >>"
            ));
            objs.push(format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ));
        }
        write_minimal_pdf(&book_pdf, &objs);
    }
    let book_rev = crate::engine::file_revision(&book_pdf).unwrap();
    let req = copy::CopyRequest {
        first_page: 1,
        first_offset: 0,
        last_page: 2_000,
        last_offset: None,
        first_text: None,
        last_text: None,
    };
    let grant = crate::application::grant::Grant::acquire(book_pdf).unwrap();
    let outcome = copy::copy_file(copy::TextSource::pdf(grant, book_rev), &req, false).unwrap();
    assert_eq!(outcome.total_pages, 2_000);
    assert_eq!(outcome.problems.count, 0);
    assert!(!outcome.truncated);
    assert!(outcome.text.starts_with("Book page 1\n"));
    assert!(outcome.text.contains("\nBook page 1000\n"));
    assert!(outcome.text.ends_with("Book page 2000"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn portioned_copy_refuses_a_replaced_pdf_even_with_cached_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let grant = crate::application::grant::Grant::acquire(path.clone()).unwrap();
    let revision = crate::engine::file_revision(&path).unwrap();
    std::fs::rename(&path, dir.path().join("original.pdf")).unwrap();
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let request = copy::CopyRequest {
        first_page: 1,
        first_offset: 0,
        last_page: 2,
        last_offset: None,
        first_text: Some(complete("Old text")),
        last_text: None,
    };
    let error =
        copy::copy_file(copy::TextSource::pdf(grant, revision), &request, false).unwrap_err();
    assert_eq!(
        error,
        "The document was replaced or modified. Reopen it before continuing."
    );
}

#[allow(dead_code)]
fn write_minimal_pdf(path: &std::path::Path, objs: &[String]) {
    let mut out = Vec::<u8>::from(&b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n"[..]);
    let mut offsets = vec![0usize];
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    std::fs::write(path, out).unwrap();
}

#[test]
fn review_paragraph_quads_handles_format_chars_syriac_and_ligature_fallback() {
    let syriac = inventory("syriac");
    // Format characters (\u{200F} RLM, \u{00AD} soft hyphen) and whitespace are ignored.
    let quads = syriac.review_paragraph_quads(&["\u{200F}ܫܠܡܐ"], "  ܫܠܵ\u{00AD}ܡܵܐ  ");
    assert_eq!(quads.len(), 1);
    assert_eq!(
        quads,
        syriac.select(5, 11).unwrap().quads,
        "second Syriac line must resolve to exact PDF-space quads"
    );

    // Empty / whitespace-only / non-matching sources return no quads.
    assert!(
        syriac
            .review_paragraph_quads(&[], " \t\n\u{200F} ")
            .is_empty()
    );
    assert!(syriac.review_paragraph_quads(&[], "missing").is_empty());

    // Ligature page: indexed search text falls back when normalized source ("office") differs
    // from raw PDF text ("oﬃce").
    let mut ligature = inventory("ligature");
    ligature.index_search([0., 0., 600., 800.]);
    let ligature_quads = ligature.review_paragraph_quads(&[], "office");
    assert_eq!(ligature_quads, ligature.select(0, 4).unwrap().quads);
}

#[test]
fn paragraph_copy_across_unloaded_pages_follows_the_selected_text() {
    let request = copy::CopyRequest {
        first_page: 1,
        first_offset: 3,
        last_page: 3,
        last_offset: Some(4),
        first_text: Some(complete("tail")),
        last_text: Some(complete("head")),
    };
    let copy = |middle: &str, collapse| {
        copy::copy_in_portions(&request, collapse, 100, |pages, emit| {
            assert_eq!(pages.collect::<Vec<_>>(), [2]);
            emit(2, Ok(complete(middle)));
            Ok(())
        })
        .unwrap()
        .text
    };
    for (middle, expected) in [
        ("", "tail head"),
        ("\n", "tail\n\nhead"),
        ("page-", "tail pagehead"),
        ("page-\n", "tail page-\n\nhead"),
        ("in-\r\nside", "tail inside head"),
    ] {
        let resident = ["tail", middle, "head"]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(copy::collapse_paragraphs(&resident), expected);
        assert_eq!(copy(middle, true), expected);
    }
    assert_eq!(copy("middle", false), "tail\nmiddle\nhead");
}

#[test]
fn glyphless_marks_fit_narrow_letters_and_stop_halfway_to_the_next_word() {
    let word = |text: &str, x: f64, width: f64| {
        json!({
            "str":text, "dir":"ltr", "transform":[20.,0.,0.,20.,x,40.],
            "width":width, "height":20., "fontName":"f", "hasEOL":false, "spaceWidth":10.
        })
    };
    let page = Inventory::from_data(json!({
        "kind":"text","content":{"styles":{"f":{"glyphlessFont":true,
        "ascent":1., "descent":0., "charWidths":{"i":500,"m":500}}},
        "items":[word("iim ",10.,40.),word("mi",41.,20.)]}
    }))
    .unwrap();
    let prefix = page.select(0, 2).unwrap();
    // In proportional type two i's take less room than one m.
    assert!((20.0..24.0).contains(&prefix.quads[0][2]));
    assert_eq!(page.mark_quads(0, 2).unwrap(), prefix.quads);
    let whole = page.select(0, 3).unwrap();
    assert_eq!(whole.text, "iim");
    let [left, top, right, _, _, bottom, ..] = whole.quads[0];
    assert!(left < 10.);
    assert!((right - 40.5).abs() < 1e-9);
    assert_eq!(page.match_quads(0, 3, true).unwrap(), whole.quads);
    assert_eq!(words_under(&page, &[[left, bottom, right, top]]), "iim");
    assert!((page.select(4, 6).unwrap().quads[0][0] - right).abs() < 1e-9);
}

#[test]
fn shared_glyphless_rows_cover_descenders_without_moving_other_fonts() {
    let item = |s: &str, x: f64, y: f64| {
        json!({
            "str": s, "dir":"ltr", "transform":[24.,0.,0.,24.,x,y],
            "width": 12., "height":24., "fontName":"f", "hasEOL":false
        })
    };
    let reply = |family: &str, widths: Value, rows: Vec<Value>| {
        json!({
            "kind":"text", "content":{"styles":{"f":{"fontFamily":family, "glyphlessFont":family=="monospace" && widths.get("g")==Some(&json!(500)),
            "ascent":1., "descent":-0.001, "charWidths":widths}}, "items":rows}
        })
    };
    let pairs = || vec![item("g", 10., 100.), item("y", 22., 100.)];
    let widths = json!({"g":500, "y":500});
    let page = Inventory::from_data(reply("monospace", widths.clone(), pairs())).unwrap();
    // Both EVB and Tesseract use the same font. The stored cap top is 124;
    // a descender six points below the shared baseline belongs to this line.
    assert_eq!(page.hit([11., 94.]), Some(0));
    assert_eq!(page.hit([11., 125.]), None);
    assert_eq!(
        page.select(0, 1).unwrap().quads,
        [[8.4, 124., 22., 124., 8.4, 92., 22., 92.]]
    );
    let hit = Occurrence {
        page_match_index: 0,
        start_offset: 0,
        end_offset: 1,
    };
    assert_eq!(
        page.occurrence(&hit).unwrap().quads,
        page.select(0, 1).unwrap().quads
    );
    // A line of a scan that lies a little askew is one line too.
    let mut askew = pairs();
    askew[0]["transform"] = json!([24., 0.24, -0.24, 24., 10., 100.]);
    askew[1]["transform"] = json!([24., 0.24, -0.24, 24., 22., 100.12]);
    let askew = Inventory::from_data(reply("monospace", widths.clone(), askew)).unwrap();
    assert_eq!(askew.hit([11., 94.]), Some(0));
    assert_eq!(askew.hit([24., 94.]), Some(1));
    // Tesseract also writes it as upright words that step along the baseline.
    let mut stepped = pairs();
    stepped[1]["transform"] = json!([24., 0., 0., 24., 22., 99.8]);
    stepped.insert(1, item(" ", 21., 100.));
    let stepped = Inventory::from_data(reply("monospace", widths.clone(), stepped)).unwrap();
    assert_eq!(stepped.hit([11., 94.]), Some(0));
    // Words fitted one by one keep their own boxes.
    let mut fitted = pairs();
    fitted[1]["transform"] = json!([24., 0., 0., 24., 22., 98.]);
    let fitted = Inventory::from_data(reply("monospace", widths.clone(), fitted)).unwrap();
    assert_eq!(fitted.hit([11., 94.]), None);
    for (dir, transform, height, first_quad) in [
        (
            "ltr",
            [0., 24., -24., 0., 10., 100.],
            24.,
            [-14., 98.4, -14., 112., 18., 98.4, 18., 112.],
        ),
        (
            "ttb",
            [24., 0., 0., 24., 10., 100.],
            24.,
            [22., 100., 22., 76., -2., 100., -2., 76.],
        ),
    ] {
        let mut runs = pairs();
        for run in &mut runs {
            run["dir"] = json!(dir);
            run["transform"] = json!(transform);
            run["height"] = json!(height);
        }
        let turned = Inventory::from_data(reply("monospace", widths.clone(), runs)).unwrap();
        for (a, b) in turned.select(0, 1).unwrap().quads[0].iter().zip(first_quad) {
            assert!((a - b).abs() < 1e-9, "{dir}: {a} != {b}");
        }
    }
    for (family, advances) in [
        ("serif", widths.clone()),
        ("monospace", json!({"g":590,"y":550})),
    ] {
        let ordinary = Inventory::from_data(reply(family, advances, pairs())).unwrap();
        assert_eq!(ordinary.hit([11., 94.]), None);
        assert_eq!(ordinary.select(0, 1).unwrap().quads[0][5], 99.976);
    }
    let mut painted_mono = reply("monospace", widths.clone(), pairs());
    painted_mono["content"]["styles"]["f"]
        .as_object_mut()
        .unwrap()
        .remove("glyphlessFont");
    let painted_mono = Inventory::from_data(painted_mono).unwrap();
    assert_eq!(
        painted_mono.hit([11., 94.]),
        None,
        "visible embedded monospace can report exactly the same widths and descriptor"
    );
    let mut mixed = reply("monospace", widths.clone(), pairs());
    let mut note = item("1", 21., 108.);
    note["fontName"] = json!("note");
    mixed["content"]["items"]
        .as_array_mut()
        .unwrap()
        .insert(1, note);
    let mut broken = mixed.clone();
    broken["content"]["items"][1]["hasEOL"] = json!(true);
    let broken = Inventory::from_data(broken).unwrap();
    assert_eq!(
        broken.select(0, 1).unwrap().quads[0][5],
        99.976,
        "a line break after painted text ends the row"
    );
    let mixed = Inventory::from_data(mixed).unwrap();
    assert_eq!(mixed.select(0, 1).unwrap().quads[0][5], 92.);
    assert_eq!(
        mixed.select(1, 2).unwrap().quads[0][5],
        103.2,
        "painted footnote must keep its own depth"
    );
    // No shared baseline on an isolated, individually fitted glyph.
    let single = Inventory::from_data(reply(
        "monospace",
        widths.clone(),
        vec![item("g", 10., 100.)],
    ))
    .unwrap();
    assert_eq!(single.hit([11., 94.]), None);

    // A leaning block beside the line does not lie under it.
    let mut beside = pairs();
    for (word, along) in [("g", 0.), ("y", 12.)] {
        let (sin, cos) = (-5_f64).to_radians().sin_cos();
        let mut run = item(word, 0., 0.);
        run["transform"] = json!([
            24. * cos,
            24. * sin,
            -24. * sin,
            24. * cos,
            37. + along * cos,
            75. + along * sin
        ]);
        beside.push(run);
    }
    let beside = Inventory::from_data(reply("monospace", widths.clone(), beside)).unwrap();
    assert_eq!(beside.hit([11., 94.]), Some(0));

    // Lines that step down: the lower one starts under the last word, where the two are closest.
    let falling = vec![
        item("g", 10., 100.),
        item("y", 110., 97.5),
        item("g", 110., 71.5),
        item("y", 210., 69.),
    ];
    let falling = Inventory::from_data(reply("monospace", widths.clone(), falling)).unwrap();
    let bottom = falling.select(1, 2).unwrap().quads[0][5];
    assert!(
        (95.5..97.).contains(&bottom),
        "the selection reaches {bottom}, into the letters of the line below"
    );

    let mut tight = pairs();
    tight.extend([item("g", 10., 75.), item("y", 22., 75.)]);
    let tight = Inventory::from_data(reply("monospace", widths, tight)).unwrap();
    assert_eq!(
        tight.hit([11., 99.25]),
        None,
        "the gap between neighboring rows must remain clear"
    );
    assert_eq!(
        tight.select(2, 3).unwrap().quads[0][1],
        99.,
        "a tight neighbor must retain its accent top"
    );
}

fn djvu_page(size: [u32; 2], text: &str, zones: &[(&str, u32, &str, [f64; 4])]) -> Value {
    let zones: Vec<_> = zones
        .iter()
        .map(|(kind, line, text, [l, b, r, t])| {
            json!({"type": kind, "lineId": line, "text": text,
                "xmin": l, "ymin": b, "xmax": r, "ymax": t})
        })
        .collect();
    json!({"text": text, "pageWidth": size[0], "pageHeight": size[1], "zones": zones})
}

/// A DjVu page as the viewport shows it, with its text read.
fn djvu_layer(page: Value) -> layer::Layer {
    let mut text = layer::Layer::default();
    text.djvu_turns = Some(Default::default());
    text.place([placed(1)].into_iter());
    assert_eq!(text.request(1, 1), Some(djvu_text_query(1)));
    text.answer_djvu_for_test(1, page);
    // It has no structure, notes or links to read.
    assert_eq!(text.request(1, 1), None);
    text
}

#[test]
fn a_djvu_is_selected_by_whole_words_across_lines() {
    let mut text = djvu_layer(djvu_page(
        [612, 792],
        "The fox\nran home",
        &[
            ("word", 0, "The", [50., 700., 110., 720.]),
            ("word", 0, "fox", [120., 700., 180., 720.]),
            ("word", 1, "ran", [50., 660., 110., 680.]),
            ("word", 1, "home", [120., 660., 200., 680.]),
        ],
    ));
    assert_eq!(text.cursor(pointer(55., 82.)), gpui::CursorStyle::IBeam);
    assert_eq!(text.cursor(pointer(400., 400.)), gpui::CursorStyle::Arrow);
    // From inside "The" to inside "ran": both are taken whole, live and copied.
    text.begin(pointer(75., 82.), 1);
    text.extend(pointer(85., 122.));
    assert_eq!(text.copy_text(), "The fox\nran");
    assert_eq!(
        text.selected()[0].1.quads,
        [
            [50., 720., 110., 720., 50., 700., 110., 700.],
            [120., 720., 180., 720., 120., 700., 180., 700.],
            [50., 680., 110., 680., 50., 660., 110., 660.],
        ]
    );
    // Two clicks take a word, on its last letter too, and three the line.
    for x in [55., 107.] {
        text.begin(pointer(x, 82.), 2);
        assert_eq!(text.copy_text(), "The", "{x}");
    }
    text.begin(pointer(140., 122.), 3);
    assert_eq!(text.copy_text(), "ran home");
}

#[test]
fn find_uses_the_gap_between_languages_without_changing_copy() {
    let page = Inventory::from_data(json!({"kind":"text", "content":{"items":[
        {"str":"😀ﬃ 日本語文 horizontal","hasEOL":true,"dir":"ltr","transform":[20,0,0,20,200,750],"width":220,"height":20},
        {"str":"日本語文","hasEOL":false,"dir":"ltr","transform":[20,0,0,20,200,700],"width":80,"height":20},
        {"str":"horizontal","hasEOL":false,"dir":"ltr","transform":[20,0,0,20,281,702],"width":87,"height":20}
    ], "styles":{}}}))
    .unwrap();
    let mut layer = page_of(page, json!([]));
    layer.begin(pointer(222., 82.), 3);
    let phrase = layer.selected_phrase().unwrap();
    assert_eq!(
        (phrase.text.as_str(), phrase.at),
        ("日本語文 horizontal", 20)
    );
    assert_eq!(layer.copy_text(), "日本語文horizontal");
}

#[test]
fn words_of_a_djvu_are_searched_from_their_place_in_its_search_text() {
    // Search reads "exam\u{ad}ple\nrow": the joined word keeps BROKEN_LINE and moves the ones after it.
    let mut text = djvu_layer(djvu_page(
        [612, 792],
        "exam-\nple\nrow",
        &[
            ("word", 0, "exam-", [50., 700., 110., 720.]),
            ("word", 1, "ple", [50., 660., 110., 680.]),
            ("word", 2, "row", [50., 620., 110., 640.]),
        ],
    ));
    text.begin(pointer(75., 162.), 2);
    let phrase = text.selected_phrase().unwrap();
    assert_eq!((phrase.text.as_str(), phrase.at), ("row", 9));
}

#[test]
fn a_djvu_with_boxes_for_lines_only_is_selected_by_lines() {
    let mut text = djvu_layer(djvu_page(
        [612, 792],
        "one two three\nfour",
        &[
            ("line", 0, "one two three", [50., 700., 310., 720.]),
            ("line", 1, "four", [50., 660., 130., 680.]),
        ],
    ));
    text.begin(pointer(115., 82.), 1);
    text.extend(pointer(175., 82.));
    assert_eq!(text.copy_text(), "one two three");
    text.begin(pointer(150., 82.), 2);
    assert_eq!(text.copy_text(), "one two three");
}

#[test]
fn right_to_left_words_of_a_djvu_are_copied_in_reading_order() {
    let mut text = djvu_layer(djvu_page(
        [612, 792],
        "שלום עולם",
        &[
            ("word", 0, "שלום", [300., 700., 380., 720.]),
            ("word", 0, "עולם", [200., 700., 280., 720.]),
        ],
    ));
    // The line starts at its right edge.
    text.begin(pointer(375., 82.), 1);
    text.extend(pointer(355., 82.));
    assert_eq!(text.copy_text(), "שלום");
    text.extend(pointer(205., 82.));
    assert_eq!(text.copy_text(), "שלום עולם");
}

/// The boxes lie on the ink of `search-marker.djvu` as measured for each orientation: 300x140 raw
/// pixels, the word at (45, 94)-(105, 116).
#[test]
fn the_text_of_a_turned_djvu_page_lies_over_its_word() {
    let read = || {
        let zones = [("word", 0, "MARKER", [45., 94., 105., 116.])];
        let value = djvu_page([300, 140], "MARKER", &zones);
        Inventory::from_data(json!({"op": "page-text", "value": value})).unwrap()
    };
    let found = indexed_hit(0, 0, "MARKER");
    for (turn, view, [l, b, r, t]) in [
        (0, [0., 0., 300., 140.], [45., 94., 105., 116.]),
        (90, [0., 0., 140., 300.], [24., 45., 46., 105.]),
        (180, [0., 0., 300., 140.], [195., 24., 255., 46.]),
        (270, [0., 0., 140., 300.], [94., 195., 116., 255.]),
    ] {
        let mut page = read();
        page.place_zones(view, turn);
        let over = vec![[l, t, r, t, l, b, r, b]];
        assert_eq!(page.select(0, 6).unwrap().quads, over, "{turn}");
        assert_eq!(page.zone_quads(&found), Some(over), "{turn}");
        // A match of another reading of the page is not marked.
        assert_eq!(page.zone_quads(&indexed_hit(0, 0, "MARKED")), None);
    }
    // Boxes measured on an image of another size are not used, but the text can be copied.
    let mut page = read();
    page.place_zones([0., 0., 140., 300.], 0);
    assert_eq!(page.zone_quads(&found), None);
    let all = page.select(0, 6).unwrap();
    assert_eq!((all.text, all.quads.len()), ("MARKER", 0));
}

#[test]
fn a_double_click_on_the_last_letter_takes_its_word() {
    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    text.request(1, 1);
    text.receive(1, Some(layer::PageData::Text(inventory("ligature"))));
    text.begin(pointer(148., 92.), 2);
    assert_eq!(text.copy_text(), "oﬃce");
}

/// The engine's reading of a page whose font draws "ffi" with one glyph. It names no width for
/// letters that share a glyph.
#[test]
fn a_match_inside_a_glyph_of_several_letters_marks_the_whole_glyph() {
    let data = json!({"kind": "text", "content": {"items": [{
        "str": "office", "dir": "ltr", "transform": [20., 0., 0., 20., 40., 200.],
        "width": 47.12, "height": 20., "fontName": "f", "hasEOL": false}],
        "styles": {"f": {"fontFamily": "sans-serif", "ascent": 0.718, "descent": -0.207,
            "vertical": false, "charWidths": {"o": 556, "c": 500, "e": 500}}}, "lang": null}});
    let mut page = Inventory::from_data(data).unwrap();
    page.index_search([0., 0., 400., 300.]);
    let marked = |text: &str| {
        let hit = hit_with_context("office", 0, "office".find(text).unwrap(), text);
        let query = crate::search::Query {
            text: text.into(),
            ..Default::default()
        };
        let hits = std::slice::from_ref(&hit);
        let (start, end) = page
            .visual_hit_range(&Default::default(), &query, hits, &hit)
            .unwrap();
        let quads = page.mark_quads(start, end).unwrap();
        assert_eq!(quads.len(), 1, "{text}");
        [quads[0][0].round(), quads[0][2].round()]
    };
    // o is 11.12 wide, the glyph 16, c and e 10 each.
    assert_eq!(marked("fi"), [51., 67.]);
    assert_eq!(marked("ff"), [51., 67.]);
    assert_eq!(marked("of"), [40., 67.]);
    assert_eq!(marked("ice"), [51., 87.]);
    assert_eq!(marked("ce"), [67., 87.]);
}

#[gpui::test]
fn partial_page_a11y_keeps_text_readable_and_hides_unpainted_links_and_notes(
    cx: &mut gpui::TestAppContext,
) {
    // Window y = 792 - pdf_y; painted band covers window y in [0, 350) -> pdf_y in (442, 792].
    let painted_top = vec![gpui::Bounds::new(
        pointer(0., 0.),
        gpui::size(gpui::px(612.), gpui::px(350.)),
    )];

    for tagged in [false, true] {
        let mut text = layer::Layer::default();
        text.place_with_clips([(placed(1), Some(painted_top.clone()))].into_iter());
        assert!(text.request(1, 1).is_some());
        let inventory = marked_inventory(&[
            ("mc0", "Top visible text", 72.0, 700.0),
            ("mc1", "Top link label", 72.0, 685.0),
            ("mc2", "Bottom hidden row text", 72.0, 140.0),
            ("mc3", "Bottom link label", 72.0, 105.0),
        ]);
        text.receive(1, Some(layer::PageData::Text(inventory)));
        assert_eq!(text.request(1, 1).unwrap()["kind"], "structure");
        let tree_json = if tagged {
            json!({
                "kind": "structure",
                "tree": {
                    "role": "Root",
                    "children": [
                        {"role": "P", "children": [{"id": "mc0", "type": "content"}]},
                        {"role": "Link", "children": [
                            {"id": "mc1", "type": "content"},
                            {"id": "10R", "type": "annotation"}
                        ]},
                        {"role": "P", "children": [{"id": "mc2", "type": "content"}]},
                        {"role": "Link", "children": [
                            {"id": "mc3", "type": "content"},
                            {"id": "11R", "type": "annotation"}
                        ]}
                    ]
                }
            })
        } else {
            json!({"kind": "structure", "tree": null})
        };
        text.receive(1, layer::PageData::decode(tree_json));
        assert_eq!(text.request(1, 1).unwrap()["kind"], "annotations");
        text.receive(
            1,
            layer::PageData::decode(json!({
                "kind": "annotations",
                "annotations": [
                    {"subtype": "Link", "id": "10R", "rect": [72, 680, 180, 705], "url": "https://top.example.invalid"},
                    {"subtype": "Link", "id": "11R", "rect": [72, 100, 180, 125], "url": "https://bottom.example.invalid"}
                ]
            })),
        );
        text.read_notes = true;
        assert_eq!(text.request(1, 1).unwrap()["kind"], "annotations");
        text.receive(
            1,
            layer::PageData::decode(json!({
                "kind": "annotations",
                "annotations": [
                    {"subtype": "FreeText", "id": "20R", "rect": [220, 680, 240, 700], "contentsObj": {"str": "Top saved note"}},
                    {"subtype": "FreeText", "id": "21R", "rect": [220, 100, 240, 120], "contentsObj": {"str": "Bottom saved note"}}
                ]
            })),
        );

        let remarks = vec![
            layer::Remark {
                page: 1,
                role: accesskit::Role::Button,
                name: "Top remark".into(),
                rect: [260., 680., 280., 700.],
                focused: false,
                id: "note-top".into(),
            },
            layer::Remark {
                page: 1,
                role: accesskit::Role::Button,
                name: "Bottom remark".into(),
                rect: [260., 100., 280., 120.],
                focused: false,
                id: "note-bottom".into(),
            },
        ];
        let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut probe = A11yProbeView::new(text.clone(), actions.clone());
        probe.remarks = remarks;
        let runs = probe.runs.clone();
        let (_, wcx) = cx.add_window_view(move |_, _| probe);
        wcx.simulate_accessibility_activation();
        let tree_str = wcx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
            window.debug_a11y_tree_json().expect("a11y tree")
        });
        // Page text on both sharp and blank rows stays readable for accessibility.
        assert!(
            tree_str.contains("Top visible text"),
            "tagged={tagged}: {tree_str}"
        );
        assert!(
            tree_str.contains("Bottom hidden row text"),
            "tagged={tagged}: {tree_str}"
        );
        assert!(
            tree_str.contains("Bottom link label"),
            "tagged={tagged}: {tree_str}"
        );
        // The bottom row is readable even while its raster is clipped.
        let runs = runs.borrow();
        let position = |character_index| accesskit::TextPosition {
            node: runs[2].id,
            character_index,
        };
        let request = accesskit::TextSelection {
            anchor: position(0),
            focus: position(if tagged { 6 } else { 1 }),
        };
        let (anchor, focus) = layer::resolve_text_selection(&text, &runs, &request).unwrap();
        assert!(text.select_accessible(anchor, focus));
        assert_eq!(text.copy_text(), "Bottom");
        // Painted link, saved note, and remark are exposed.
        assert!(
            tree_str.contains("top.example.invalid"),
            "tagged={tagged}: {tree_str}"
        );
        assert!(
            tree_str.contains("Top saved note"),
            "tagged={tagged}: {tree_str}"
        );
        assert!(
            tree_str.contains("Top remark"),
            "tagged={tagged}: {tree_str}"
        );
        // Unpainted link, saved note, and remark must not advertise a place or action.
        assert!(
            !tree_str.contains("bottom.example.invalid"),
            "unpainted link must not advertise destination (tagged={tagged}): {tree_str}"
        );
        assert!(
            !tree_str.contains("Bottom saved note"),
            "unpainted saved note must not be emitted (tagged={tagged}): {tree_str}"
        );
        assert!(
            !tree_str.contains("Bottom remark"),
            "unpainted remark must not be emitted (tagged={tagged}): {tree_str}"
        );
        let emitted = actions.borrow();
        assert_eq!(
            emitted.len(),
            2,
            "only top painted link + top painted remark may have actions (tagged={tagged}): {emitted:?}"
        );
        assert!(emitted.iter().any(|(_, p)| matches!(
            p,
            layer::Press::Link(key)
                if matches!(
                    text.link_target(*key),
                    Some(layer::LinkTarget::External(ref url))
                        if url.host_str() == Some("top.example.invalid")
                )
        )));
        assert!(emitted.iter().any(|(_, p)| matches!(
            p,
            layer::Press::Annotation { id, focusable: true } if id == "note-top"
        )));
    }
}

#[test]
fn stored_ocr_marks_keep_old_and_new_quotations() {
    use crate::pilot_edit::geometry::Rect;
    let page = crate::layout::PageBox {
        view_box: [0., 0., 200., 200.],
        user_unit: 1.,
        rotation: 90,
    };
    let item = |s: &str, dir: &str, y: f64| {
        json!({
            "str":s,"dir":dir,"transform":[20.,0.,0.,20.,10.,y],"width":70.,
            "height":20.,"fontName":"f","hasEOL":true
        })
    };
    let text = Inventory::from_data(json!({
        "kind":"text","content":{"styles":{"f":{"glyphlessFont":true,"ascent":1.,"descent":0.,
        "charWidths":{"m":500,"i":500,"l":500,"o":500,"n":500}}},
        "items":[item("million","ltr",100.),item("אבmilגד","rtl",50.),item("iimAmWW","ltr",20.)]}
    }))
    .unwrap();
    let old = [10., 100., 30., 120.];
    let read = |r| text.words_under(page, &[Rect::from_pdf(page, r).unwrap()]);
    assert_eq!(read(old), "mi");
    // Old m and new A have exactly the same two boundaries.
    assert_eq!(read([30., 20., 40., 40.]), "m");
    assert_eq!(read([9., 99., 35., 121.]), "mi");
    assert_eq!(read([8., 49., 82., 121.]), "million אבmilגד");
    let ltr = [(0, 1), (0, 2), (1, 4), (4, 7), (0, 7)];
    let rtl = [(8, 10), (10, 12), (13, 15), (8, 15)];
    for (start, end) in ltr.into_iter().chain(rtl) {
        let selection = text.select(start, end).unwrap();
        let rects: Vec<_> = selection
            .quads
            .iter()
            .map(|&[l, t, r, _, _, b, ..]| [l, b, r, t])
            .collect();
        let marks: Vec<_> = rects
            .iter()
            .map(|&r| Rect::from_pdf(page, r).unwrap())
            .collect();
        assert_eq!(text.words_under(page, &marks), selection.text);
    }
}

#[test]
fn late_text_for_the_same_page_does_not_take_its_new_read() {
    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    assert_eq!(text.request(41, 1), Some(text_query(1)));
    text.place(std::iter::empty());
    text.cancelled(41);
    text.place([placed(1)].into_iter());
    assert_eq!(text.request(42, 1), Some(text_query(1)));
    text.cancelled(41);
    assert_eq!(
        text.receive(41, Some(layer::PageData::Text(inventory_empty()))),
        None
    );
    assert_eq!(
        text.receive(42, Some(layer::PageData::Text(inventory_partial()))),
        Some(1)
    );
    assert_eq!(text.status(1), layer::TextStatus::Partial);
}

#[gpui::test]
fn screen_reader_set_text_selection_selects_passage_on_untagged_and_multi_page_pdf(
    cx: &mut gpui::TestAppContext,
) {
    let page1 = marked_inventory(&[
        ("p1a", "First sentence here.", 72.0, 720.0),
        ("p1b", "Second line on page one.", 72.0, 690.0),
    ]);
    let page2 = marked_inventory(&[("p2a", "Opening words on page two.", 72.0, 720.0)]);
    let mut layer = layer::Layer::default();
    for (number, inv) in [(1, page1), (2, page2)] {
        layer.place((1..=number).map(placed));
        assert!(layer.request(1, 1).is_some());
        layer.receive(1, Some(layer::PageData::Text(inv)));
        assert_eq!(layer.request(1, 1).unwrap()["kind"], "structure");
        layer.receive(1, Some(layer::PageData::Structure(None)));
        assert_eq!(layer.request(1, 1).unwrap()["kind"], "annotations");
        layer.receive(
            1,
            layer::PageData::decode(json!({"kind": "annotations", "annotations": []})),
        );
    }

    let probe = A11yProbeView::new(layer.clone(), Default::default());
    let runs = probe.runs.clone();
    let selection = probe.selection.clone();
    let (view, cx) = cx.add_window_view(move |_, _| probe);
    cx.simulate_accessibility_activation();
    cx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    });
    let published = runs.borrow().clone();
    assert!(
        published.len() >= 3,
        "expected runs across both pages: {published:?}"
    );

    // This font has no per-letter widths. Each word is one selectable cluster,
    // so "sentence" follows the "First" and space clusters.
    let p1_first = published.iter().find(|r| r.page == 1).unwrap();
    let sel = accesskit::TextSelection {
        anchor: accesskit::TextPosition {
            node: p1_first.id,
            character_index: 2,
        },
        focus: accesskit::TextPosition {
            node: p1_first.id,
            character_index: 3,
        },
    };
    let (anchor, focus) = layer::resolve_text_selection(&layer, &published, &sel).unwrap();
    assert!(layer.select_accessible(anchor, focus));
    assert_eq!(layer.copy_text(), "sentence");

    // Re-render and verify the published AccessKit Document node echoes the selection back.
    view.update(cx, |probe, cx| {
        probe.layer = layer.clone();
        cx.notify();
    });
    cx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    });
    let echoed = selection.borrow().expect("published text_selection");
    assert_eq!(echoed.anchor.character_index, 2);
    assert_eq!(echoed.focus.character_index, 3);

    // Select backwards across a page boundary (page 2 -> page 1).
    let p1_last = published.iter().rfind(|r| r.page == 1).unwrap();
    let p2_first = published.iter().find(|r| r.page == 2).unwrap();
    let cross = accesskit::TextSelection {
        anchor: accesskit::TextPosition {
            node: p2_first.id,
            character_index: 1, // "Opening"
        },
        focus: accesskit::TextPosition {
            node: p1_last.id,
            character_index: 0,
        },
    };
    let (anchor, focus) = layer::resolve_text_selection(&layer, &published, &cross).unwrap();
    assert!(layer.select_accessible(anchor, focus));
    // The final item has its own line break in addition to the page separator.
    assert_eq!(layer.copy_text(), "Second line on page one.\n\nOpening");

    // Unknown or stale node IDs must be ignored cleanly.
    let stale = accesskit::TextSelection {
        anchor: accesskit::TextPosition {
            node: accesskit::NodeId(u64::MAX),
            character_index: 0,
        },
        focus: accesskit::TextPosition {
            node: p1_first.id,
            character_index: 2,
        },
    };
    assert!(layer::resolve_text_selection(&layer, &published, &stale).is_none());
}

#[gpui::test]
fn screen_reader_set_text_selection_selects_passage_on_tagged_pdf_and_djvu(
    cx: &mut gpui::TestAppContext,
) {
    // 1. Tagged PDF with multiple marked-content spans joined into one TextRun.
    let inv = marked_inventory(&[("mc0", "Alpha", 72.0, 720.0), ("mc1", "Beta", 140.0, 720.0)]);
    let mut tagged = layer::Layer::default();
    tagged.place([placed(1)].into_iter());
    assert!(tagged.request(1, 1).is_some());
    tagged.receive(1, Some(layer::PageData::Text(inv)));
    assert_eq!(tagged.request(1, 1).unwrap()["kind"], "structure");
    tagged.receive(
        1,
        layer::PageData::decode(json!({
            "kind": "structure",
            "tree": {
                "role": "Root",
                "children": [{
                    "role": "P",
                    "children": [
                        {"type": "content", "id": "mc0"},
                        {"type": "content", "id": "mc1"}
                    ]
                }]
            }
        })),
    );
    assert_eq!(tagged.request(1, 1).unwrap()["kind"], "annotations");
    tagged.receive(
        1,
        layer::PageData::decode(json!({"kind": "annotations", "annotations": []})),
    );

    let probe = A11yProbeView::new(tagged.clone(), Default::default());
    let runs = probe.runs.clone();
    let (view, cx) = cx.add_window_view(move |_, _| probe);
    cx.simulate_accessibility_activation();
    cx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    });
    let published = runs.borrow().clone();
    assert_eq!(published.len(), 1);
    // "Alpha Beta": select "Beta" (character indices 6..10).
    let sel = accesskit::TextSelection {
        anchor: accesskit::TextPosition {
            node: published[0].id,
            character_index: 6,
        },
        focus: accesskit::TextPosition {
            node: published[0].id,
            character_index: 10,
        },
    };
    let (anchor, focus) = layer::resolve_text_selection(&tagged, &published, &sel).unwrap();
    assert!(tagged.select_accessible(anchor, focus));
    assert_eq!(tagged.copy_text(), "Beta");

    // 2. DjVu page with word zones.
    let mut djvu = djvu_layer(djvu_page(
        [612, 792],
        "Hello world again",
        &[
            ("word", 0, "Hello", [72., 700., 130., 720.]),
            ("word", 0, "world", [140., 700., 200., 720.]),
            ("word", 0, "again", [210., 700., 270., 720.]),
        ],
    ));
    view.update(cx, |probe, cx| {
        probe.layer = djvu.clone();
        cx.notify();
    });
    cx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    });
    let djvu_runs = runs.borrow().clone();
    assert!(
        djvu_runs.len() >= 2,
        "expected DjVu word runs: {djvu_runs:?}"
    );
    let word_run = &djvu_runs[1];
    let djvu_sel = accesskit::TextSelection {
        anchor: accesskit::TextPosition {
            node: word_run.id,
            character_index: 0,
        },
        focus: accesskit::TextPosition {
            node: word_run.id,
            character_index: 5,
        },
    };
    let (anchor, focus) = layer::resolve_text_selection(&djvu, &djvu_runs, &djvu_sel).unwrap();
    assert!(djvu.select_accessible(anchor, focus));
    assert_eq!(djvu.copy_text().trim(), "world");
}

#[gpui::test]
fn tagged_ranges_never_copy_unspoken_or_reordered_text(cx: &mut gpui::TestAppContext) {
    for (first, last) in [("c", "a"), ("a", "c")] {
        let inv = marked_inventory(&[
            ("a", "Alpha", 72., 720.),
            ("b", "Secret", 72., 690.),
            ("c", "Gamma", 72., 660.),
        ]);
        let mut layer = layer::Layer::default();
        layer.place([placed(1)].into_iter());
        layer.request(1, 1);
        layer.receive(1, Some(layer::PageData::Text(inv)));
        layer.request(2, 1);
        layer.receive(2,layer::PageData::decode(json!({"kind":"structure","tree":{"role":"Root","children":[{"role":"P","children":[{"type":"content","id":first},{"type":"content","id":last}]}]}})));
        let probe = A11yProbeView::new(layer.clone(), Default::default());
        let runs = probe.runs.clone();
        let (_, visual) = cx.add_window_view(move |_, _| probe);
        visual.simulate_accessibility_activation();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let runs = runs.borrow();
        let position = |character_index| accesskit::TextPosition {
            node: runs[0].id,
            character_index,
        };
        for (start, end) in [(0, 11), (11, 0)] {
            let range = accesskit::TextSelection {
                anchor: position(start),
                focus: position(end),
            };
            assert!(layer::resolve_text_selection(&layer, &runs, &range).is_none());
            assert_eq!(layer.copy_text(), "");
        }
        let range = accesskit::TextSelection {
            anchor: position(0),
            focus: position(5),
        };
        let (anchor, focus) = layer::resolve_text_selection(&layer, &runs, &range).unwrap();
        assert!(layer.select_accessible(anchor, focus));
        assert_eq!(
            layer.copy_text(),
            if first == "a" { "Alpha" } else { "Gamma" }
        );
    }
}

pub(crate) fn first_character_action(
    id: accesskit::NodeId,
) -> (layer::PublishedRun, accesskit::ActionData) {
    let page = inventory("emoji");
    let nodes = page.text_nodes(TURNS[0], 1., accesskit::Rect::ZERO, 100);
    let run = layer::PublishedRun::from_untagged(1, id, 0, nodes[0].1.character_lengths());
    let position = |character_index| accesskit::TextPosition {
        node: id,
        character_index,
    };
    (
        run,
        accesskit::ActionData::SetTextSelection(accesskit::TextSelection {
            anchor: position(0),
            focus: position(1),
        }),
    )
}

fn skipped_word_page() -> layer::Layer {
    let mut layer = layer::Layer::default();
    layer.place([placed(1)].into_iter());
    layer.request(1, 1);
    layer.receive(
        1,
        Some(layer::PageData::Text(marked_inventory(&[
            ("a", "Alpha", 72., 720.),
            ("b", "Secret", 72., 690.),
            ("c", "Gamma", 72., 660.),
        ]))),
    );
    layer
}

#[gpui::test]
fn nested_link_selection_follows_spoken_children(cx: &mut gpui::TestAppContext) {
    for (first, link) in [("b", "a"), ("a", "b")] {
        let mut layer = skipped_word_page();
        layer.request(2, 1);
        layer.receive(2,layer::PageData::decode(json!({"kind":"structure","tree":{"role":"Root","children":[{"role":"P","children":[{"type":"content","id":first},{"role":"Link","children":[{"type":"content","id":link}]},{"type":"content","id":"c"}]}]}})));
        let probe = A11yProbeView::new(layer.clone(), Default::default());
        let runs = probe.runs.clone();
        let echo = probe.selection.clone();
        let (view, visual) = cx.add_window_view(move |_, _| probe);
        visual.simulate_accessibility_activation();
        let nodes = visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            crate::ui::a11y_nodes(window)
        });
        let position = |word: &str, character_index| {
            let node = nodes
                .values()
                .find(|n| n["aria"]["role"] == "TextRun" && n["aria"]["value"] == word)
                .unwrap();
            accesskit::TextPosition {
                node: accesskit::NodeId(node["accesskit_id"].as_str().unwrap().parse().unwrap()),
                character_index,
            }
        };
        let a = position("Alpha", 0);
        let c = position("Gamma", 5);
        for (anchor, focus) in [(a, c), (c, a)] {
            let request = accesskit::TextSelection { anchor, focus };
            let resolved = layer::resolve_text_selection(&layer, &runs.borrow(), &request);
            if first == "b" {
                assert!(
                    resolved.is_none(),
                    "Secret precedes Alpha in the spoken paragraph"
                );
                continue;
            }
            let (start, end) = resolved.unwrap();
            assert!(layer.select_accessible(start, end));
            assert_eq!(layer.copy_text(), "Alpha\nSecret\nGamma");
            let mut drag = layer.clone();
            drag.begin(pointer(73., 70.), 1);
            drag.release(pointer(101., 130.));
            assert_eq!(drag.copy_text(), layer.copy_text());
            assert_eq!(layer.selected()[0].1.quads, drag.selected()[0].1.quads);
            visual.update(|window, cx| {
                view.update(cx, |probe, cx| {
                    probe.layer = layer.clone();
                    cx.notify();
                });
                window.refresh();
                window.draw(cx).clear(cx);
            });
            assert_eq!(*echo.borrow(), Some(request));
        }
    }
}

#[test]
fn partial_painted_cluster_is_not_a_whole_selection() {
    let mut ligature = page_of(inventory("ligature"), json!([]));
    assert!(ligature.select_accessible((1, 1), (1, 4)));
    assert_eq!(ligature.copy_text(), "ﬃ");
    let mut layer = skipped_word_page();
    assert!(!layer.select_accessible((1, 0), (1, 2)));
    assert_eq!(layer.copy_text(), "");
}

#[test]
fn page_worker_prepares_pdf_search_and_turned_djvu_geometry_before_delivery() {
    let mut layer = layer::Layer::default();
    layer.place([placed(1)].into_iter());
    layer.request(10, 1).unwrap();
    let pages = [crate::layout::PageBox {
        view_box: placed(1).view,
        rotation: 0,
        user_unit: 1.,
    }];
    let geometry = layer.pending_text_box(&pages);
    let Some(layer::PageData::Text(text)) =
        layer::PageData::decode_for_page(corpus()["emoji"].take(), geometry)
    else {
        panic!()
    };
    assert!(text.search.is_some());
    assert_eq!(layer.receive(9, None), None);
    assert!(layer.request(11, 1).is_none());
    assert_eq!(
        layer.receive(10, Some(layer::PageData::Text(text))),
        Some(1)
    );
    assert_eq!(layer.resident(1).unwrap().text(), inventory("emoji").text());

    let value = djvu_page(
        [300, 140],
        "MARKER",
        &[("word", 0, "MARKER", [45., 94., 105., 116.])],
    );
    let data = json!({"op":"page-text", "value":value});
    let Some(layer::PageData::Text(text)) =
        layer::PageData::decode_for_page(data, Some(([0., 0., 140., 300.], 90)))
    else {
        panic!()
    };
    assert_eq!(
        text.select(0, 6).unwrap().quads,
        [[24., 105., 46., 105., 24., 45., 46., 45.]]
    );
}
