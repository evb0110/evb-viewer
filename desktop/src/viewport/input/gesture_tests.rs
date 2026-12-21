use crate::viewport::{Viewer, editor::Tool, figures::Figure, tab::tests::editable_tab};
use gpui::{
    Entity, Modifiers, MouseButton::Left, Pixels, Point, ScrollDelta, ScrollEvent,
    VisualTestContext, point, px,
};
use serde_json::json;
use std::fs;

const ID: &str = "evb-shape:square";

fn saved_square(view: &Entity<Viewer>, cx: &mut VisualTestContext) -> Point<Pixels> {
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            let entity = serde_json::from_value(json!({
                "kind":"shape", "identity":{"id":ID,"pdfRef":"15 0 R"}, "pageIndex":0,
                "revision":1,"persistedRevision":1,"deleted":false,"tool":"rectangle",
                "rect":{"left":0.1,"top":0.1,"width":0.2,"height":0.2},
                "strokeColor":"#ff0000","strokeWidth":2,"fill":null,"opacity":1
            }))
            .unwrap();
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.import(vec![entity], "rev-1").unwrap();
            viewer.commit_edits(edits, cx);
            cx.notify();
        })
    });
    cx.run_until_parked();
    at(view, cx, 0.2, 0.2)
}

fn at(view: &Entity<Viewer>, cx: &VisualTestContext, x: f32, y: f32) -> Point<Pixels> {
    cx.read(|cx| {
        let bounds = view
            .read(cx)
            .document
            .as_ref()
            .unwrap()
            .text
            .placement(1)
            .unwrap()
            .bounds;
        bounds.origin + point(bounds.size.width * x, bounds.size.height * y)
    })
}

fn clean(view: &Entity<Viewer>, cx: &VisualTestContext) {
    cx.read(|cx| {
        let doc = view.read(cx).document.as_ref().unwrap();
        let edits = doc.edits.as_ref().unwrap();
        assert!(!edits.dirty());
        assert!(!edits.can_undo());
        assert!(doc.changed_pages.is_empty());
    });
}

#[gpui::test]
fn placing_a_label_waits_for_the_drag_width_before_editing(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("label-width", cx);
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.arm(Tool::Text, cx)));
    cx.run_until_parked();
    let p = at(&view, cx, 0.15, 0.2);
    let q = at(&view, cx, 0.5, 0.24);
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    cx.simulate_mouse_move(q, Left, Modifiers::none());
    cx.read(|cx| assert!(!view.read(cx).editor.composing()));
    cx.simulate_mouse_up(q, Left, Modifiers::none());
    cx.read(|cx| assert!(view.read(cx).editor.composing()));
    cx.simulate_input("Drag-sized label");
    cx.read(|cx| {
        assert_eq!(
            view.read(cx).note_draft(cx).unwrap().text,
            "Drag-sized label"
        )
    });
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn click_jitter_selects_without_a_move_or_an_undo_step(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("carry-jitter", cx);
    let p = saved_square(&view, cx);
    let q = p + point(px(3.), px(4.));
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    cx.simulate_mouse_move(q, Left, Modifiers::none());
    cx.simulate_mouse_up(q, Left, Modifiers::none());
    cx.read(|cx| assert_eq!(view.read(cx).editor.selected(), Some(ID)));
    clean(&view, cx);
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    cx.simulate_mouse_up(p + point(px(6.), px(0.)), Left, Modifiers::none());
    cx.read(|cx| assert!(view.read(cx).edit_snapshot().unwrap().1.can_undo()));
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_drag_hides_the_saved_square_until_escape_then_selection_clears(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("carry-escape", cx);
    let p = saved_square(&view, cx);
    let q = p + point(px(100.), px(20.));
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    clean(&view, cx);
    cx.simulate_mouse_move(q, Left, Modifiers::none());
    cx.read(|cx| {
        let doc = view.read(cx).document.as_ref().unwrap();
        assert!(!doc.edits.as_ref().unwrap().dirty());
        assert_eq!(
            doc.changed_pages[&1].0["edits"]["entries"],
            json!([{"action":"delete","id":"15R"}])
        );
    });
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_up(q, Left, Modifiers::none());
    clean(&view, cx);
    cx.read(|cx| assert_eq!(view.read(cx).editor.selected(), Some(ID)));
    cx.simulate_keystrokes("escape");
    cx.read(|cx| assert_eq!(view.read(cx).editor.selected(), None));
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn escape_peels_the_stroke_then_the_tool_and_keeps_styles(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("ink-escape", cx);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.editor.color = Some("#ff0000");
            viewer.arm(Tool::Draw, cx);
        })
    });
    cx.run_until_parked();
    let p = at(&view, cx, 0.2, 0.2);
    let q = p + point(px(100.), px(20.));
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    cx.simulate_mouse_move(q, Left, Modifiers::none());
    cx.read(|cx| assert!(view.read(cx).editor.stroke.is_some()));
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_up(q, Left, Modifiers::none());
    clean(&view, cx);
    cx.read(|cx| assert_eq!(view.read(cx).editor.tool, Some(Tool::Draw)));
    cx.simulate_keystrokes("escape");
    cx.read(|cx| {
        let editor = &view.read(cx).editor;
        assert_eq!(editor.tool, None);
        assert_eq!(editor.color, Some("#ff0000"));
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn blur_cancels_a_held_drag(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("carry-blur", cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, _| assert!(window.is_window_active()));
    let p = saved_square(&view, cx);
    let q = p + point(px(100.), px(20.));
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    cx.simulate_mouse_move(q, Left, Modifiers::none());
    cx.read(|cx| assert!(view.read(cx).editor.carry.is_some()));
    cx.deactivate_window();
    cx.update(|window, _| assert!(!window.is_window_active()));
    cx.read(|cx| assert!(view.read(cx).editor.carry.is_none()));
    cx.simulate_mouse_up(q, Left, Modifiers::none());
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_released_pointer_completes_the_drag_once_even_if_mouse_up_was_lost(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("carry-release", cx);
    let p = saved_square(&view, cx);
    let q = p + point(px(100.), px(20.));
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    cx.simulate_mouse_move(q, Left, Modifiers::none());
    cx.simulate_mouse_move(q, None, Modifiers::none());
    cx.read(|cx| assert!(view.read(cx).edit_snapshot().unwrap().1.can_undo()));
    cx.simulate_mouse_up(q, Left, Modifiers::none());
    cx.read(|cx| {
        let mut edits = view.read(cx).edit_snapshot().unwrap().1;
        assert!(edits.undo());
        assert!(!edits.can_undo());
        assert!(!edits.dirty());
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn releasing_after_scroll_uses_the_new_page_placement(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("sketch-release", cx);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.arm(Tool::Shape(Figure::Rectangle), cx)
        })
    });
    cx.run_until_parked();
    let p = at(&view, cx, 0.15, 0.12);
    let q = at(&view, cx, 0.3, 0.2);
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    cx.simulate_mouse_move(q, Left, Modifiers::none());
    cx.simulate_event(ScrollEvent {
        position: q,
        delta: ScrollDelta::Lines(point(0., -1.)),
        ..Default::default()
    });
    assert!(at(&view, cx, 0.3, 0.2).y < q.y);
    cx.simulate_mouse_up(q, Left, Modifiers::none());
    cx.read(|cx| {
        let doc = view.read(cx).document.as_ref().unwrap();
        let y = doc.text.pdf_point(q).unwrap().1[1];
        let square = doc.edits.as_ref().unwrap().live().next().unwrap();
        let rect = &square.fields["rect"];
        let bottom = rect["top"].as_f64().unwrap() + rect["height"].as_f64().unwrap();
        assert!((bottom - (1. - y / 792.)).abs() < 1e-5);
    });
    let _ = fs::remove_dir_all(dir);
}
