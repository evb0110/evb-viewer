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
        text.receive(1, 2, Some(layer::PageData::Text(inventory("mixed"))))
            .is_none()
    );
    assert_eq!(text.bytes(), 0);
    assert_eq!(text.request(2, 2), Some(text_query(2)));
    text.receive(2, 2, Some(layer::PageData::Text(inventory("emoji"))));
    text.place([placed(2), placed(1)].into_iter());
    assert_eq!(text.request(3, 2), Some(text_query(1)));
    text.receive(3, 3, Some(layer::PageData::Text(inventory("ligature"))));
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
        text.receive(
            n as u64,
            n as u64,
            Some(layer::PageData::Text(inventory("emoji"))),
        );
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
fn shift_click_reads_a_page_that_left_before_it_was_in_the_range() {
    let mut text = layer::Layer::default();
    let load = |text: &mut layer::Layer, n: usize| {
        text.place([placed(n)].into_iter());
        assert_eq!(text.request(n as u64, n), Some(text_query(n as u32)));
        let data = Some(layer::PageData::Text(inventory("emoji")));
        text.receive(n as u64, n as u64, data);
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
    text.receive(4, 4, Some(layer::PageData::Text(inventory("emoji"))));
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
        assert_eq!(at.fraction(page, 0), Some(expected));
    }
}

pub(crate) fn linked_page(annotations: Value) -> layer::Layer {
    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    text.request(1, 1);
    text.receive(1, 1, Some(layer::PageData::Text(inventory("emoji"))));
    text.request(1, 1);
    text.receive(1, 1, Some(layer::PageData::Structure(None)));
    text.request(1, 1);
    text.receive(
        1,
        1,
        layer::PageData::decode(json!({"kind":"annotations","annotations":annotations})),
    );
    text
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
    text.receive(1, 1, Some(layer::PageData::Text(inventory("mixed"))));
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
    too_large.text.reserve(8 << 20);
    text.receive(1, 1, Some(layer::PageData::Text(too_large)));
    assert_eq!(text.status(2), layer::TextStatus::Unavailable);
    assert_eq!(text.bytes(), 0);
    assert_eq!(text.request(1, 1), Some(text_query(3)));
    text.receive(1, 1, Some(layer::PageData::Text(inventory("emoji"))));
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
fn saved_notes_follow_visible_pages_and_reject_stale_or_repeated_cursors() {
    let mut text = layer::Layer::default();
    text.place([placed(1)].into_iter());
    text.request(1, 1);
    text.receive(1, 1, Some(layer::PageData::Text(inventory("mixed"))));
    let text_bytes = text.bytes();
    // Without notes, the structure and then the links are read (M16).
    assert_eq!(text.request(1, 1).unwrap()["kind"], "structure");
    text.receive(
        1,
        1,
        layer::PageData::decode(json!({"kind":"structure","tree":null})),
    );
    let links = json!({"kind":"annotations","pageNumber":1,"intent":"display","startIndex":0});
    assert_eq!(text.request(1, 1), Some(links));
    text.lost_in_flight();
    assert!(text.request(1, 1).is_none());
    text.read_notes = true;
    let first = json!({"kind":"annotations","pageNumber":1,"intent":"display","startIndex":0});
    assert_eq!(text.request(1, 1), Some(first.clone()));
    assert!(text.request(1, 1).is_none());
    let batch = || {
        layer::PageData::decode(json!({
            "kind":"annotations", "nextIndex":2,
            "annotations":[{"subtype":"Highlight"}, {"subtype":"FreeText",
                "id":"18R", "rect":[0,5,120,24], "contentsObj":{"str":"ܫܠܳܡܳܐ"}}]
        }))
    };
    text.receive(1, 2, batch());
    assert_eq!(text.bytes(), text_bytes);
    assert_eq!(text.request(2, 1), Some(first));
    text.receive(2, 2, batch());
    assert!(text.bytes() > text_bytes);
    assert_eq!(text.request(2, 1).unwrap()["startIndex"], 2);
    text.receive(
        2,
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
    text.receive(1, 1, Some(layer::PageData::Text(inventory("mixed"))));
    assert_eq!(text.request(1, 1).unwrap()["kind"], "structure");
    text.receive(1, 1, Some(layer::PageData::Structure(None)));
    assert_eq!(text.request(1, 1).unwrap()["kind"], "annotations");
    text.receive(
        1,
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
    text.receive(1, 1, Some(layer::PageData::Text(inventory("mixed"))));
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
    text.receive(1, 1, Some(layer::PageData::Text(inventory_empty())));
    assert_eq!(text.status(1), layer::TextStatus::Empty);
    assert_eq!(text.status(1).as_str(), "empty");

    // Partial / truncated text page.
    assert!(text.request(1, 1).is_some());
    text.receive(1, 1, Some(layer::PageData::Text(inventory_partial())));
    assert_eq!(text.status(2), layer::TextStatus::Partial);
    assert_eq!(text.status(2).as_str(), "partial");

    // Failed / unavailable text read.
    assert!(text.request(1, 1).is_some());
    text.receive(1, 1, None);
    assert_eq!(text.status(3), layer::TextStatus::Unavailable);
    assert_eq!(text.status(3).as_str(), "unavailable");

    // Normal complete text page.
    assert!(text.request(1, 1).is_some());
    text.receive(1, 1, Some(layer::PageData::Text(inventory("emoji"))));
    assert_eq!(text.status(4), layer::TextStatus::Ready);
    assert_eq!(text.status(4).as_str(), "ready");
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
fn drifted_ocr_hits_use_the_page_ordinals_of_the_requested_window() {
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
        for (hit, (_, expected)) in hits.iter().zip(examples) {
            let range = page.visual_hit_range(&visuals, &query, &hits, hit);
            let (start, end) = range.unwrap_or_else(|| panic!("lost hit {hit:?} for {query:?}"));
            let selected = page.select(start, end).unwrap();
            assert_eq!(selected.text, expected);
            assert!(!selected.quads.is_empty());
        }
    }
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
            let hit = indexed_hit(ordinal, start, matched);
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
    text.receive(1, 1, Some(layer::PageData::Text(inventory("mixed"))));
    text.request(2, 1);
    text.receive(2, 2, Some(layer::PageData::Text(inventory("syriac"))));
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
        2,
        layer::PageData::decode(json!({
            "kind":"destination", "destination":[{"num":22,"gen":0},{"name":"XYZ"},null,560,null]
        })),
    );
    assert_eq!(
        text.request(3, 1),
        Some(json!({"kind":"pageIndex","ref":{"num":22,"gen":0}}))
    );
    text.receive(3, 3, Some(layer::PageData::PageIndex(Some(5))));
    let Some(layer::LinkTarget::Page(6, at)) = text.target_at(pointer(110., 92.)) else {
        panic!("named destination did not resolve");
    };
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        user_unit: 1.,
        rotation: 0,
    };
    assert_eq!(at.fraction(page, 0), Some(232. / 792.));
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
    assert_eq!(xyz.fraction(page, 0), Some(0.25));
    assert_eq!(xyz.fraction(page, 90), Some(0.25));
    assert_eq!(fit.fraction(page, 0), Some(0.5));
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
                "f1": { "ascent": 800, "descent": -200, "charWidths": {} }
            }
        }
    }))
    .expect("marked inventory")
}

struct A11yProbeView {
    layer: layer::Layer,
    actions: std::rc::Rc<std::cell::RefCell<Vec<layer::LinkAction>>>,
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
        div()
            .id("probe-pages")
            .role(Role::Document)
            .aria_label("Pages")
            .size_full()
            .a11y_synthetic_children(move |builder| {
                let emitted = layer.accessible(1, 1.0, Default::default(), builder);
                *actions.borrow_mut() = emitted;
            })
    }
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
    text.receive(1, 1, Some(layer::PageData::Text(inv)));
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
    text.receive(1, 1, layer::PageData::decode(tree));
    assert_eq!(text.request(1, 1).unwrap()["kind"], "annotations");
    text.receive(
        1,
        1,
        layer::PageData::decode(json!({
            "kind": "annotations",
            "annotations": [
                {"subtype": "Link", "id": "19R", "rect": [72, 395, 160, 415], "url": "https://example.invalid"}
            ]
        })),
    );
    assert!(text.select_all());

    let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let (_, cx) = cx.add_window_view({
        let layer = text.clone();
        let actions = actions.clone();
        move |_, _| A11yProbeView {
            layer: layer.clone(),
            actions: actions.clone(),
        }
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

    // Outer pages document contains the PDF Document node directly (not flattened cells).
    let (_, pages_doc) = nodes
        .iter()
        .find(|(_, n)| n["aria"]["label"].as_str() == Some("Pages"))
        .expect("Pages container");
    assert_eq!(child_roles(pages_doc), vec!["Document"]);

    let doc_id = pages_doc["children"][0].as_str().unwrap();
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
    untagged.receive(1, 1, Some(layer::PageData::Text(untagged_inv)));
    assert_eq!(untagged.request(1, 1).unwrap()["kind"], "structure");
    untagged.receive(1, 1, Some(layer::PageData::Structure(None)));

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
    tagged.receive(1, 1, Some(layer::PageData::Text(tagged_inv)));
    assert_eq!(tagged.request(1, 1).unwrap()["kind"], "structure");
    let build_start = Instant::now();
    tagged.receive(1, 1, layer::PageData::decode(big_tree));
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
    deep_layer.receive(1, 1, Some(layer::PageData::Text(deep_inv)));
    assert_eq!(deep_layer.request(1, 1).unwrap()["kind"], "structure");
    deep_layer.receive(
        1,
        1,
        layer::PageData::decode(json!({"kind": "structure", "tree": deep})),
    );

    // Render both untagged and big tagged trees and verify bounded counts + intact nesting.
    let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let (view, cx) = cx.add_window_view({
        let layer = untagged.clone();
        let actions = actions.clone();
        move |_, _| A11yProbeView {
            layer: layer.clone(),
            actions: actions.clone(),
        }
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

    cx.update(|_, cx| {
        view.update(cx, |probe, cx| {
            probe.layer = tagged.clone();
            cx.notify();
        });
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
    // Bounded at MAX_ELEMENTS (4096) plus the window and outer Pages container.
    assert!(
        nodes.len() <= 4096 + 10,
        "very long tagged page exceeded node budget: {}",
        nodes.len()
    );
    // Even after truncation at MAX_ELEMENTS, Table -> RowGroup -> Row -> Cell nesting stays valid.
    assert!(nodes.values().any(|n| n["aria"]["role"] == "Table"));
    assert!(nodes.values().any(|n| n["aria"]["role"] == "RowGroup"));
    assert!(nodes.values().any(|n| n["aria"]["role"] == "Row"));
    assert!(nodes.values().any(|n| n["aria"]["role"] == "Cell"));
    // Every emitted child has exactly one parent (no orphans/duplicates on truncation).
    let mut parents: HashMap<&str, usize> = HashMap::new();
    for node in nodes.values() {
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for child in children {
                *parents.entry(child.as_str().unwrap()).or_default() += 1;
            }
        }
    }
    for (id, &count) in &parents {
        assert_eq!(count, 1, "truncated tree node {id} has {count} parents");
    }
    assert!(
        tagged_elapsed.as_millis() < 2_000 && untagged_elapsed.as_millis() < 2_000,
        "frame emit too slow: untagged={untagged_elapsed:?} tagged={tagged_elapsed:?}"
    );
}
