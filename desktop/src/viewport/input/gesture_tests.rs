use crate::viewport::{Viewer, editor::Tool, figures::Figure, tab::tests::editable_tab};
use gpui::{
    Entity, Modifiers, MouseButton::Left, Pixels, Point, ScrollDelta, ScrollEvent,
    VisualTestContext, point, px,
};
use serde_json::json;
use std::fs;

const ID: &str = "evb-shape:square";

#[cfg(target_os = "macos")]
#[test]
fn appkit_tablet_tool_follows_its_own_proximity() {
    use evb_pointer::{PointerSample, Source, current};
    use gpui_platform_macos::MacPlatform;
    use objc2_app_kit::NSPointingDeviceType as Tool;
    let point =
        |id| PointerSample::new(MacPlatform::tablet_source(id, None)).dispatch(|| current().source);

    MacPlatform::tablet_source(7, Some((Tool::Eraser, true)));
    MacPlatform::tablet_source(8, Some((Tool::Pen, true)));
    assert_eq!(point(7), Source::Eraser);
    assert_eq!(point(8), Source::Pen);
    assert_eq!(current().source, Source::Mouse);
    MacPlatform::tablet_source(7, Some((Tool::Eraser, false)));
    assert_eq!(point(7), Source::Pen);
    assert_eq!(point(8), Source::Pen);
    MacPlatform::tablet_source(8, Some((Tool::Pen, false)));
    MacPlatform::tablet_source(7, Some((Tool::Cursor, true)));
    assert_eq!(point(7), Source::Mouse);
    MacPlatform::tablet_source(7, Some((Tool::Cursor, false)));
}

#[gpui::test]
fn image_placement_changes_nothing_until_apply_and_then_undo_removes_it(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("pending-image", cx);
    let mut png = Vec::new();
    image::RgbaImage::from_fn(160, 80, |x, _| image::Rgba([x as u8, 42, 90, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    view.update(cx, |viewer, cx| {
        viewer.zoom_to(crate::viewport::Zoom::FitHeight, viewer.centre());
        viewer.jump(1);
        cx.notify();
    });
    cx.run_until_parked();
    for key in ["escape", "enter"] {
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                window.focus(&viewer.focus, cx);
                viewer.place_image(png.clone(), cx);
            })
        });
        cx.run_until_parked();
        clean(&view, cx);
        let p = at(&view, cx, 0.5, 0.5);
        let q = at(&view, cx, 0.35, 0.30);
        cx.simulate_mouse_down(p, Left, Modifiers::none());
        cx.simulate_mouse_move(q, Left, Modifiers::none());
        cx.simulate_mouse_up(q, Left, Modifiers::none());
        cx.run_until_parked();
        let grip = image_control(&view, cx, "image-rotate").center();
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        // Drag just short of a quarter turn. Shift snaps it to exactly 90 degrees.
        let end = q + point(px(90.), px(-4.));
        cx.simulate_mouse_down(grip, Left, shift);
        cx.simulate_mouse_move(end, Left, shift);
        cx.simulate_mouse_up(end, Left, shift);
        clean(&view, cx);
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        if key == "escape" {
            clean(&view, cx);
        }
    }
    cx.read(|cx| {
        let (_, mut edits) = view.read(cx).edit_snapshot().unwrap();
        let stamp = edits.live().next().unwrap();
        assert_eq!(stamp.fields["rotation"], 90);
        let rect = crate::pilot_edit::kinds::bounds(stamp).unwrap();
        assert!(
            (rect.left + rect.width / 2. - 0.35).abs() < 0.001,
            "{rect:?}"
        );
        assert!((rect.top + rect.height / 2. - 0.30).abs() < 0.001);
        assert!(edits.undo() && !edits.dirty());
        assert_eq!(edits.live().count(), 0);
        assert!(
            view.read(cx).editor.selected.is_empty(),
            "no frame stays around an applied picture"
        );
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn partial_sharp_page_clips_rotation_catch_radius(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("partial-rotation", cx);
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(16, 8, image::Rgba([4, 56, 78, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            window.focus(&viewer.focus, cx);
            viewer.zoom_to(crate::viewport::Zoom::FitHeight, viewer.centre());
            viewer.jump(1);
            viewer.place_image(png, cx);
            viewer.hand = true;
        });
    });
    cx.run_until_parked();
    let grip = image_control(&view, cx, "image-rotate").center();
    let clipped = grip + point(px(0.), px(3.));
    let cursor = view.update(cx, |viewer, _| {
        assert_eq!(
            viewer.frame_cursor(clipped),
            Some(gpui::CursorStyle::OpenHand)
        );
        let text = &mut viewer.document.as_mut().unwrap().text;
        let page = text.placement(1).unwrap();
        let mut band = page.bounds;
        band.size.height = grip.y + px(1.) - band.top();
        text.place_with_clips(std::iter::once((page, Some(vec![band]))));
        assert_eq!(viewer.frame_cursor(grip), Some(gpui::CursorStyle::OpenHand));
        viewer.frame_cursor(clipped)
    });
    cx.simulate_mouse_down(clipped, Left, Modifiers::none());
    assert!(
        cx.read(|cx| view.read(cx).editor.carry.is_none()),
        "clipped press started rotation"
    );
    assert_eq!(cursor, None);
    cx.simulate_mouse_up(clipped, Left, Modifiers::none());
    let _ = fs::remove_dir_all(dir);
}

/// Moving the pages leaves a picture being placed as it is. A press beside it applies it.
#[gpui::test]
fn looking_around_leaves_a_picture_being_placed_and_a_press_beside_it_applies_it(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("picture-beside", cx);
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(16, 8, image::Rgba([4, 56, 78, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            window.focus(&viewer.focus, cx);
            viewer.place_image(png, cx);
            viewer.hand = true;
        })
    });
    cx.run_until_parked();
    let paper = at(&view, cx, 0.1, 0.35);
    let end = paper + point(px(0.), px(-40.));
    cx.simulate_mouse_down(paper, Left, Modifiers::none());
    cx.simulate_mouse_move(end, Left, Modifiers::none());
    cx.simulate_mouse_up(end, Left, Modifiers::none());
    cx.run_until_parked();
    assert_ne!(at(&view, cx, 0.1, 0.35), paper, "the hand moved the pages");
    let shown = at(&view, cx, 0.1, 0.35);
    cx.simulate_event(ScrollEvent {
        position: shown,
        delta: ScrollDelta::Pixels(point(px(0.), px(30.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert_ne!(at(&view, cx, 0.1, 0.35), shown, "the wheel moved the pages");
    view.update_in(cx, |viewer, _, cx| {
        viewer.jump(2);
        viewer.jump(1);
        cx.notify();
    });
    cx.run_until_parked();
    clean(&view, cx);
    assert!(cx.read(|cx| view.read(cx).editor.image.is_some()));

    view.update(cx, |viewer, _| viewer.hand = false);
    let paper = at(&view, cx, 0.1, 0.2);
    cx.simulate_click(paper, Modifiers::none());
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(viewer.editor.image.is_none() && viewer.editor.selected.is_empty());
        assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 1);
    });
    let _ = fs::remove_dir_all(dir);
}

/// A click beside the annotations lets the selection go with the hand too; moving the pages keeps it.
#[gpui::test]
fn a_hand_click_drops_the_selection_and_a_pan_keeps_it(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("hand-selection", cx);
    saved_square(&view, cx);
    view.update(cx, |viewer, _| {
        viewer.hand = true;
        viewer.editor.select(Some(ID.into()));
    });
    let paper = at(&view, cx, 0.5, 0.35);
    let selected = |cx: &VisualTestContext| cx.read(|cx| view.read(cx).editor.selected.len());
    cx.simulate_mouse_down(paper, Left, Modifiers::none());
    cx.simulate_mouse_move(paper + point(px(0.), px(-40.)), Left, Modifiers::none());
    cx.simulate_mouse_up(paper + point(px(0.), px(-40.)), Left, Modifiers::none());
    assert_eq!(selected(cx), 1);
    assert_ne!(at(&view, cx, 0.5, 0.35), paper, "the pages moved");
    cx.simulate_click(paper, Modifiers::none());
    assert_eq!(selected(cx), 0);
    let _ = fs::remove_dir_all(dir);
}

fn image_control(
    view: &Entity<Viewer>,
    cx: &VisualTestContext,
    name: &str,
) -> gpui::Bounds<Pixels> {
    cx.read(|cx| {
        view.read(cx)
            .edit_buttons
            .iter()
            .find_map(|(id, bounds)| (*id == name).then_some(*bounds))
            .unwrap_or_else(|| panic!("missing on-page control {name}"))
    })
}

#[gpui::test]
fn image_actions_follow_the_picture_flip_above_it_and_commit_only_on_apply(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("image-actions", cx);
    cx.simulate_accessibility_activation();
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(160, 80, image::Rgba([4, 56, 78, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    for action in ["image-cancel", "image-apply"] {
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                window.focus(&viewer.focus, cx);
                viewer.zoom_to(crate::viewport::Zoom::FitHeight, viewer.centre());
                viewer.jump(1);
                viewer.place_image(png.clone(), cx);
            })
        });
        cx.run_until_parked();
        let center = at(&view, cx, 0.5, 0.5);
        assert!(image_control(&view, cx, "image-cancel").top() > center.y);
        let bottom = at(&view, cx, 0.90, 0.96);
        cx.simulate_mouse_down(center, Left, Modifiers::none());
        cx.simulate_mouse_move(bottom, Left, Modifiers::none());
        cx.simulate_mouse_up(bottom, Left, Modifiers::none());
        cx.run_until_parked();
        let grip = image_control(&view, cx, "image-rotate");
        let control = image_control(&view, cx, action);
        let pane = cx.read(|cx| view.read(cx).page_hitbox.as_ref().unwrap().bounds);
        assert!(
            control.bottom() < grip.top(),
            "bar did not flip above the grip"
        );
        assert!(pane.contains(&control.origin) && pane.contains(&control.bottom_right()));
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            for name in ["Rotate image", "Apply to Page", "Cancel"] {
                assert!(tree.contains(name), "missing image action {name}");
            }
        });
        clean(&view, cx);
        cx.simulate_click(control.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.editor.image.is_none());
            let (_, edits) = viewer.edit_snapshot().unwrap();
            assert_eq!(edits.live().count(), usize::from(action == "image-apply"));
        });
    }
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn shift_on_an_image_grip_resizes_in_its_turned_axes(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("stamp-grip", cx);
    cx.update(|_,cx|view.update(cx,|viewer,cx|{
        let stamp = serde_json::from_value(json!({"kind":"placed-image","identity":{"id":"stamp","pdfRef":"13 0 R"},"pageIndex":0,
            "revision":1,"persistedRevision":1,"deleted":false,"rotation":90,
            "rect":{"left":120./612.,"top":120./792.,"width":120./612.,"height":60./792.},
            "image":{"objectNumber":22}})).unwrap();
        let (_,mut edits)=viewer.edit_snapshot().unwrap();
        edits.import(vec![stamp],"rev-1").unwrap();
        viewer.commit_edits(edits,cx);
        viewer.editor.select(Some("stamp".into()));
        cx.notify();
    }));
    cx.run_until_parked();
    // Local bottom right is the painted bottom left. Drag it off the diagonal.
    let p = at(&view, cx, 150. / 612., 210. / 792.);
    let q = at(&view, cx, 140. / 612., 270. / 792.);
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    cx.simulate_mouse_down(p, Left, shift);
    cx.simulate_mouse_move(q, Left, shift);
    cx.simulate_mouse_up(q, Left, shift);
    cx.read(|cx| {
        let (_, mut edits) = view.read(cx).edit_snapshot().unwrap();
        let rect = crate::pilot_edit::kinds::bounds(edits.get("stamp").unwrap()).unwrap();
        assert!(rect.width * 612. > 150., "grip did not resize {rect:?}");
        assert!((rect.width * 612. - rect.height * 792. * 2.).abs() < 0.01);
        let (cx, cy) = (
            (rect.left + rect.width / 2.) * 612.,
            (rect.top + rect.height / 2.) * 792.,
        );
        assert!((cx + rect.height * 396. - 210.).abs() < 0.01);
        assert!((cy - rect.width * 306. - 90.).abs() < 0.01);
        assert!(edits.undo() && !edits.dirty());
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn mixed_label_angles_turn_as_one_command(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("label-rotation", cx);
    cx.update(|_,cx|view.update(cx,|viewer,cx|{
        let rows = [("first",0,0.2),("second",90,0.6)].map(|(id,angle,x)| {
            serde_json::from_value(json!({"kind":"text-box","identity":{"id":id},"pageIndex":0,
                "revision":1,"persistedRevision":1,"deleted":false,"text":id,"fontSize":12,"rotation":angle,
                "rect":{"left":x,"top":0.2,"width":0.2,"height":0.05},"color":"#111827"})).unwrap()
        });
        let (_,mut edits) = viewer.edit_snapshot().unwrap();
        edits.import(rows.into(),"rev-1").unwrap();
        viewer.commit_edits(edits,cx);
        viewer.editor.selected=vec!["first".into(),"second".into()];
        cx.notify();
    }));
    open_annotations_panel(&view, cx);
    for (name, angles) in [
        ("style-turn-right", [90, 180]),
        ("style-turn-left", [270, 0]),
    ] {
        let button = cx
            .read(|cx| {
                view.read(cx)
                    .style_buttons
                    .iter()
                    .find(|(id, _)| *id == name)
                    .map(|(_, rect)| rect.center())
            })
            .expect("both selected labels can turn");
        cx.simulate_click(button, Modifiers::none());
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            for (id, angle) in ["first", "second"].into_iter().zip(angles) {
                assert_eq!(edits.get(id).unwrap().fields["rotation"], angle);
            }
            assert!(edits.undo() && !edits.dirty());
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
    }
    let _ = fs::remove_dir_all(dir);
}

fn group(view: &Entity<Viewer>, cx: &mut VisualTestContext) -> [Point<Pixels>; 2] {
    cx.update(|_, cx| view.update(cx, |viewer, cx| {
        let rows = [
            json!({"kind":"shape", "identity":{"id":ID,"pdfRef":"15 0 R"}, "pageIndex":0,
                "revision":1,"persistedRevision":1,"deleted":false,"tool":"rectangle",
                "rect":{"left":0.1,"top":0.1,"width":0.2,"height":0.2},
                "strokeColor":"#ff0000","strokeWidth":2,"fill":null,"opacity":1}),
            json!({"kind":"note","identity":{"id":"pin","pdfRef":"16 0 R"}, "pageIndex":0,
                "revision":1,"persistedRevision":1,"deleted":false,"contents":"Host",
                "position":{"left":0.58,"top":0.18,"width":0.04,"height":0.04},"color":"#00aa00","open":false}),
            json!({"kind":"text-markup","identity":{"id":"marked","pdfRef":"24 0 R"}, "pageIndex":2,
                "revision":1,"persistedRevision":1,"deleted":false,"subtype":"Highlight",
                "quadPoints":[{"left":0.3,"top":0.1,"width":0.25,"height":0.02}],"color":"#ffff00","contents":"Third","opacity":0.4}),
        ];
        let (_, mut edits) = viewer.edit_snapshot().unwrap();
        edits.import(rows.into_iter().map(|row| serde_json::from_value(row).unwrap()).collect(),"rev-1").unwrap();
        viewer.commit_edits(edits,cx);
        cx.notify();
    }));
    cx.run_until_parked();
    [at(view, cx, 0.1, 0.2), at(view, cx, 0.6, 0.2)]
}

#[gpui::test]
fn undo_removing_a_rectangle_ends_its_held_resize(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("undo-held-resize", cx);
    view.update_in(cx, |viewer, _, cx| {
        viewer.arm(Tool::Shape(Figure::Rectangle), cx)
    });
    cx.run_until_parked();
    let start = at(&view, cx, 0.1, 0.1);
    let end = at(&view, cx, 0.3, 0.3);
    cx.simulate_mouse_down(start, Left, Modifiers::none());
    cx.simulate_mouse_move(end, Left, Modifiers::none());
    cx.simulate_mouse_up(end, Left, Modifiers::none());
    cx.run_until_parked();
    let handle = at(&view, cx, 0.1, 0.2);
    cx.simulate_click(handle, Modifiers::none());
    let moved = at(&view, cx, 0.06, 0.2);
    cx.simulate_mouse_down(handle, Left, Modifiers::none());
    cx.simulate_mouse_move(moved, Left, Modifiers::none());
    assert_eq!(
        cx.read(|cx| view.read(cx).gesture_cursor()),
        Some(gpui::CursorStyle::ResizeLeftRight)
    );

    view.update_in(cx, |viewer, window, cx| {
        viewer.handle_undo_redo(false, window, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 0);
        assert_eq!(viewer.gesture_cursor(), None);
    });
    cx.simulate_mouse_up(moved, Left, Modifiers::none());
    cx.read(|cx| {
        let (_, edits) = view.read(cx).edit_snapshot().unwrap();
        assert_eq!(edits.live().count(), 0);
        assert!(edits.can_redo());
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn scrollbar_strip_takes_cursor_precedence_over_a_resize_handle(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("resize-under-scrollbar", cx);
    let handle = saved_square(&view, cx);
    cx.simulate_click(handle, Modifiers::none());
    view.update_in(cx, |viewer, _, cx| {
        assert_eq!(
            viewer.frame_cursor(handle),
            Some(gpui::CursorStyle::ResizeLeftRight)
        );
        // Put the right edge of the viewport just past the painted handle.
        viewer.viewport.0 = f64::from(f32::from(handle.x) - viewer.origin.0) + 2.;
        assert_eq!(viewer.page_cursor_at(handle, cx), gpui::CursorStyle::Arrow);
        assert!(viewer.scrollbar_down(handle));
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn every_resize_handle_moves_its_edges_and_keeps_the_opposite_fixed(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("resize-grips", cx);
    let p = saved_square(&view, cx);
    cx.simulate_click(p, Modifiers::none());
    for (x, y) in [
        (-1., -1.),
        (0., -1.),
        (1., -1.),
        (1., 0.),
        (1., 1.),
        (0., 1.),
        (-1., 1.),
        (-1., 0.),
    ] {
        let from = at(&view, cx, 0.2 + 0.1 * x, 0.2 + 0.1 * y);
        let to = at(&view, cx, 0.2 + 0.15 * x, 0.2 + 0.15 * y);
        cx.simulate_mouse_down(from, Left, Modifiers::none());
        cx.simulate_mouse_move(to, Left, Modifiers::none());
        cx.simulate_mouse_up(to, Left, Modifiers::none());
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let rect = crate::pilot_edit::kinds::bounds(edits.get(ID).unwrap()).unwrap();
            let expected = [
                if x < 0. { 0.05 } else { 0.1 },
                if y < 0. { 0.05 } else { 0.1 },
                if x == 0. { 0.2 } else { 0.25 },
                if y == 0. { 0.2 } else { 0.25 },
            ];
            for (value, target) in [rect.left, rect.top, rect.width, rect.height]
                .into_iter()
                .zip(expected)
            {
                assert!(
                    (value - target).abs() < 1e-5,
                    "grip ({x},{y}) produced {rect:?}"
                );
            }
            assert!(edits.undo() && !edits.dirty());
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
    }
    let _ = fs::remove_dir_all(dir);
}

fn pointer(view: &Entity<Viewer>, cx: &mut VisualTestContext) -> String {
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |_, cx| cx.notify());
        window.draw(cx).clear(cx);
    });
    cx.read(|cx| {
        cx.debug_state()["windows"][0]["cursor_style"]
            .as_str()
            .unwrap()
            .to_owned()
    })
}

#[gpui::test]
fn the_pointer_shows_the_grip_and_keeps_it_for_the_whole_drag(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("grip-pointer", cx);
    let p = saved_square(&view, cx);
    let edge = at(&view, cx, 0.1, 0.15);
    let elsewhere = at(&view, cx, 0.5, 0.15);
    let toolbar = point(px(200.), px(10.));

    cx.simulate_mouse_move(edge, None, Modifiers::none());
    assert_eq!(pointer(&view, cx), "PointingHand");
    cx.simulate_click(p, Modifiers::none());
    for (x, y, arrows) in [
        (-1., -1., "ResizeUpLeftDownRight"),
        (0., -1., "ResizeUpDown"),
        (1., -1., "ResizeUpRightDownLeft"),
        (1., 0., "ResizeLeftRight"),
        (1., 1., "ResizeUpLeftDownRight"),
        (0., 1., "ResizeUpDown"),
        (-1., 1., "ResizeUpRightDownLeft"),
        (-1., 0., "ResizeLeftRight"),
    ] {
        let grip = at(&view, cx, 0.2 + 0.1 * x, 0.2 + 0.1 * y);
        cx.simulate_mouse_move(grip, None, Modifiers::none());
        assert_eq!(pointer(&view, cx), arrows, "over grip ({x},{y})");
        cx.simulate_mouse_down(grip, Left, Modifiers::none());
        for over in [grip, edge, p, elsewhere, toolbar] {
            cx.simulate_mouse_move(over, Left, Modifiers::none());
            assert_eq!(pointer(&view, cx), arrows, "dragging grip ({x},{y})");
        }
        cx.update(|_, cx| view.update(cx, |viewer, _| viewer.cancel_annotation()));
        cx.simulate_mouse_up(toolbar, Left, Modifiers::none());
    }

    cx.simulate_mouse_move(edge, None, Modifiers::none());
    assert_eq!(pointer(&view, cx), "OpenHand");
    cx.simulate_mouse_down(edge, Left, Modifiers::none());
    for over in [p, elsewhere, toolbar] {
        cx.simulate_mouse_move(over, Left, Modifiers::none());
        assert_eq!(pointer(&view, cx), "ClosedHand");
    }
    cx.update(|_, cx| view.update(cx, |viewer, _| viewer.cancel_annotation()));
    cx.simulate_mouse_up(elsewhere, Left, Modifiers::none());
    cx.simulate_mouse_move(elsewhere, None, Modifiers::none());
    assert_eq!(pointer(&view, cx), "Arrow");

    // The release can be lost outside the window: the first move without a button ends the drag.
    let thumb = crate::viewport::Drag::Thumb(gpui::Axis::Vertical, Default::default());
    let area = crate::viewport::Drag::Area(p, p);
    for drag in [thumb, area] {
        cx.update(|_, cx| view.update(cx, |viewer, _| viewer.drag = Some(drag)));
        cx.simulate_mouse_move(edge, None, Modifiers::none());
        cx.read(|cx| assert!(view.read(cx).drag.is_none()));
        assert_eq!(pointer(&view, cx), "OpenHand");
    }
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn group_toggle_nudge_recolor_and_delete_are_single_commands(cx: &mut gpui::TestAppContext) {
    use crate::shell::commands::Action;
    let (dir, view, cx) = editable_tab("multi-selection", cx);
    let [p, q] = group(&view, cx);
    cx.simulate_click(p, Modifiers::none());
    cx.simulate_click(
        q,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    cx.simulate_keystrokes("shift-right");
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            for (id, left) in [(ID, 0.1), ("pin", 0.58)] {
                let moved = crate::pilot_edit::kinds::bounds(edits.get(id).unwrap()).unwrap();
                assert!(
                    ((moved.left - left) * 612. - 10.).abs() < 1e-6,
                    "{id} did not move ten points"
                );
            }
            assert!(edits.undo() && !edits.dirty());
            viewer.commit_edits(edits, cx);
            viewer.platform(Action::SelectAll, window, cx);
            viewer.pick_color("#8b5cf6", cx);
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            for (id, key) in [(ID, "strokeColor"), ("pin", "color"), ("marked", "color")] {
                assert_eq!(edits.get(id).unwrap().fields[key], "#8b5cf6", "{id}");
            }
            assert!(edits.undo() && !edits.dirty());
            viewer.commit_edits(edits, cx);
            viewer.delete_annotation(cx);
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            assert_eq!(edits.live().count(), 0);
            assert!(edits.undo() && !edits.dirty());
            assert_eq!(edits.live().count(), 3);
        })
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn primary_click_toggles_and_drag_stops_the_group_at_the_first_edge(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("group-drag", cx);
    let [p, q] = group(&view, cx);
    let primary = Modifiers {
        platform: cfg!(target_os = "macos"),
        control: !cfg!(target_os = "macos"),
        ..Default::default()
    };
    cx.simulate_click(p, Modifiers::none());
    cx.simulate_click(q, primary);
    let end = at(&view, cx, 0.9, 0.2);
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    cx.simulate_mouse_move(end, Left, Modifiers::none());
    cx.read(|cx| {
        let doc = view.read(cx).document.as_ref().unwrap();
        assert_eq!(
            doc.changed_pages[&1].0["edits"]["entries"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    });
    cx.simulate_mouse_up(end, Left, Modifiers::none());
    view.update(cx, |viewer, cx| {
        let (_, mut edits) = viewer.edit_snapshot().unwrap();
        for (id, left) in [(ID, 0.48), ("pin", 0.96)] {
            let moved = crate::pilot_edit::kinds::bounds(edits.get(id).unwrap()).unwrap();
            assert!(
                (moved.left - left).abs() < 1e-6,
                "{id} moved to {}",
                moved.left
            );
        }
        assert!(edits.undo() && !edits.dirty());
        viewer.commit_edits(edits, cx);
    });
    cx.simulate_click(q, primary);
    cx.simulate_keystrokes("delete");
    cx.read(|cx| {
        let (_, edits) = view.read(cx).edit_snapshot().unwrap();
        assert!(edits.get(ID).is_none() && edits.get("pin").is_some());
    });
    let _ = fs::remove_dir_all(dir);
}

fn saved_square(view: &Entity<Viewer>, cx: &mut VisualTestContext) -> Point<Pixels> {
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
    });
    cx.run_until_parked();
    at(view, cx, 0.1, 0.2)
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
fn a_dragged_rectangle_selects_the_drawings_its_lines_touch(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("select-drawings", cx);
    open_annotations_panel(&view, cx);
    let row = |id: &str, tool: &str, x: f64, locked: bool| {
        let wide = if tool == "draw" { 0.1 } else { 0.9 };
        serde_json::from_value(json!({"kind":"shape","identity":{"id":id,"pdfRef":format!("{id} 0 R")},
            "pageIndex":0,"revision":1,"persistedRevision":1,"deleted":false,"tool":tool,"readOnly":locked,
            "rect":{"left":x,"top":0.1,"width":wide,"height":0.1},
            "strokes":[[{"x":x,"y":0.1},{"x":x + 0.1,"y":0.2}]],
            "strokeColor":"#ff0000","strokeWidth":2,"fill":null,"opacity":1}))
        .unwrap()
    };
    view.update(cx, |viewer, cx| {
        let (_, mut edits) = viewer.edit_snapshot().unwrap();
        let rows = vec![
            row("10", "rectangle", 0.05, false),
            row("11", "draw", 0.1, false),
            row("12", "draw", 0.4, false),
            row("13", "draw", 0.3, true),
            row("14", "draw", 0.7, false),
        ];
        edits.import(rows, "rev-1").unwrap();
        viewer.hand = true;
        viewer.commit_edits(edits, cx);
    });
    cx.run_until_parked();
    let press = |id, cx: &mut VisualTestContext| {
        let button = button_named(id, cx).center();
        cx.simulate_click(button, Modifiers::none());
        cx.run_until_parked();
    };
    let tool = "icon-button:annotation-select-drawings";
    let drag = |from: Point<Pixels>, to, modifiers, cx: &mut VisualTestContext| {
        cx.simulate_mouse_down(from, Left, modifiers);
        cx.simulate_mouse_move(to, Left, modifiers);
        cx.simulate_mouse_up(to, Left, modifiers);
        cx.run_until_parked();
        cx.read(|cx| {
            (
                view.read(cx).editor.selected.join(" "),
                view.read(cx).area.is_some(),
            )
        })
    };
    let lefts = |cx: &VisualTestContext| {
        cx.read(|cx| {
            let (_, edits) = view.read(cx).edit_snapshot().unwrap();
            ["11", "12", "14"]
                .map(|id| Some(edits.get(id)?.fields["rect"]["left"].as_f64()? as f32))
        })
    };
    let before = [Some(0.1), Some(0.4), Some(0.7)];
    let none = Modifiers::none();

    press(tool, cx);
    let from = at(&view, cx, 0.08, 0.12);
    let jitter = drag(from, from + point(px(3.), px(3.)), none, cx);
    assert_eq!(jitter, (String::new(), true));
    // Beside the first stroke but inside its frame.
    let gap = at(&view, cx, 0.17, 0.11);
    let beside = drag(gap, at(&view, cx, 0.19, 0.13), none, cx);
    assert_eq!(beside, (String::new(), true));
    // It ends halfway through the second stroke, inside a large box, over a locked one.
    let both = drag(from, at(&view, cx, 0.45, 0.18), none, cx);
    assert_eq!(both, ("11 12".to_owned(), false));

    drag(gap, gap + point(px(30.), px(0.)), none, cx);
    let [a, b, c] = lefts(cx);
    assert!(a > before[0] && b > before[1] && c == before[2]);
    view.update(cx, |viewer, cx| viewer.history(false, cx));
    assert_eq!(lefts(cx), before);

    press(tool, cx);
    let to = at(&view, cx, 0.75, 0.18);
    let added = drag(at(&view, cx, 0.68, 0.12), to, Modifiers::shift(), cx);
    assert_eq!(added.0, "11 12 14");
    for _ in 0..2 {
        press("icon-button:annotation-delete-selected", cx);
        assert_eq!(lefts(cx), [None; 3]);
    }
    view.update(cx, |viewer, cx| viewer.history(false, cx));
    assert_eq!(lefts(cx), before);
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

fn tablet_mode(view: &Entity<Viewer>, cx: &mut VisualTestContext, tool: Tool) {
    cx.update(|_, cx| {
        cx.global_mut::<crate::shell::settings::Settings>()
            .active
            .pen_tablet_mode = true;
        view.update(cx, |viewer, cx| viewer.arm(tool, cx));
    });
    cx.run_until_parked();
}

#[gpui::test]
fn tablet_eraser_and_barrel_sweep_shapes_as_one_undo_without_a_menu(cx: &mut gpui::TestAppContext) {
    use evb_pointer::{PointerSample, Source};
    use gpui::MouseButton::{Middle, Right};
    for (source, button, tool) in [
        (Source::Eraser, Left, Tool::Note),
        (Source::Pen, Right, Tool::Draw),
        (Source::Pen, Middle, Tool::Shape(Figure::Line)),
    ] {
        let (dir, view, cx) = editable_tab("tablet-sweep", cx);
        group(&view, cx);
        let ink = view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let id = edits
                .ink(0, &[vec![[0.42, 0.1], [0.42, 0.3]]], "#123456", 2., 1.)
                .unwrap();
            viewer.commit_edits(edits, cx);
            id
        });
        tablet_mode(&view, cx, tool);
        let start = at(&view, cx, 0.06, 0.2);
        let end = at(&view, cx, 0.66, 0.2);
        PointerSample::new(source).dispatch(|| {
            cx.simulate_mouse_down(start, button, Modifiers::none());
            cx.simulate_mouse_move(end, button, Modifiers::none());
        });
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(!viewer.controls.menu_open(cx));
            let doc = viewer.document.as_ref().unwrap();
            assert_eq!(doc.edits.as_ref().unwrap().live().count(), 4);
            assert_eq!(
                doc.changed_pages
                    .get(&1)
                    .map(|(slice, _)| &slice["edits"]["entries"]),
                Some(&json!([{"action":"delete","id":"15R"}])),
                "the saved square is hidden only in this view until lift"
            );
        });
        PointerSample::new(Source::Touch).dispatch(|| {
            cx.simulate_mouse_up(end, Left, Modifiers::none());
        });
        cx.read(|cx| assert_eq!(view.read(cx).edit_snapshot().unwrap().1.live().count(), 4));
        PointerSample::new(source).dispatch(|| {
            if button == Middle {
                cx.simulate_mouse_move(end, None, Modifiers::none());
            }
            cx.simulate_mouse_up(end, button, Modifiers::none());
        });
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.editor.tool, Some(tool));
            assert!(!viewer.controls.menu_open(cx));
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            assert_eq!(edits.live().count(), 2);
            assert!(edits.get("pin").is_some() && edits.get("marked").is_some());
            assert!(edits.undo());
            assert!(edits.get(ID).is_some() && edits.get(&ink).is_some());
            assert!(edits.undo() && !edits.dirty());
        });
        let _ = fs::remove_dir_all(dir);
    }
}

#[gpui::test]
fn tablet_eraser_keeps_a_hollow_centre_and_escape_restores_the_preview(
    cx: &mut gpui::TestAppContext,
) {
    use evb_pointer::{PointerSample, Source};
    let (dir, view, cx) = editable_tab("tablet-cancel", cx);
    saved_square(&view, cx);
    let centre = at(&view, cx, 0.2, 0.2);
    tablet_mode(&view, cx, Tool::Draw);
    let eraser = || PointerSample::new(Source::Eraser);
    eraser().dispatch(|| cx.simulate_click(centre, Modifiers::none()));
    clean(&view, cx);
    let edge = at(&view, cx, 0.3, 0.2);
    eraser().dispatch(|| cx.simulate_mouse_down(centre, Left, Modifiers::none()));
    let mut sweep = eraser();
    sweep.coalesced.push([edge.x.into(), edge.y.into()]);
    sweep.dispatch(|| cx.simulate_mouse_move(centre, Left, Modifiers::none()));
    cx.read(|cx| {
        assert!(
            view.read(cx)
                .document
                .as_ref()
                .unwrap()
                .changed_pages
                .contains_key(&1)
        )
    });
    cx.simulate_keystrokes("escape");
    eraser().dispatch(|| cx.simulate_mouse_up(centre, Left, Modifiers::none()));
    clean(&view, cx);
    cx.read(|cx| assert_eq!(view.read(cx).editor.tool, Some(Tool::Draw)));
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn tablet_hover_shows_the_brush_or_eraser_until_that_pen_leaves(cx: &mut gpui::TestAppContext) {
    use evb_pointer::{PointerSample, Source};
    use gpui::{BorderStyle, MouseExitEvent};
    let (dir, view, cx) = editable_tab("tablet-hover", cx);
    tablet_mode(&view, cx, Tool::Draw);
    let p = at(&view, cx, 0.45, 0.2);
    cx.simulate_mouse_move(p, None, Modifiers::none());
    cx.read(|cx| assert!(view.read(cx).pen_ring(cx).is_none()));
    for (source, style) in [
        (Source::Pen, BorderStyle::Solid),
        (Source::Eraser, BorderStyle::Dashed),
    ] {
        let exit = || MouseExitEvent {
            position: p,
            ..Default::default()
        };
        PointerSample::new(source).dispatch(|| cx.simulate_mouse_move(p, None, Modifiers::none()));
        // The system mouse can leave as the tablet takes over the cursor.
        cx.simulate_event(exit());
        cx.read(|cx| {
            let [surround, ring] = view.read(cx).pen_ring(cx).expect("pen hover");
            assert_eq!(surround.bounds, ring.bounds.dilate(px(1.)));
            assert_ne!(surround.border_color, ring.border_color);
            assert_eq!(ring.bounds.center(), p);
            assert_eq!(ring.border_style, style);
            if source == Source::Eraser {
                assert_eq!(ring.bounds.size.width, px(16.));
            } else {
                assert!(ring.bounds.size.width >= px(4.));
            }
        });
        PointerSample::new(source).dispatch(|| cx.simulate_event(exit()));
        cx.read(|cx| assert!(view.read(cx).pen_ring(cx).is_none()));
        PointerSample::new(source).dispatch(|| {
            cx.simulate_mouse_move(p, None, Modifiers::none());
            cx.simulate_mouse_move(point(px(12.), px(5.)), None, Modifiers::none());
        });
        cx.read(|cx| {
            assert!(
                view.read(cx).pen_ring(cx).is_none(),
                "the brush stayed on the page after moving to the toolbar"
            )
        });
    }
    let _ = fs::remove_dir_all(dir);
}

/// The eraser end of a pen touches an empty place: a real pen, and nothing changes on the page.
fn pen_touch(position: Point<Pixels>, cx: &mut VisualTestContext) {
    evb_pointer::PointerSample::new(evb_pointer::Source::Eraser)
        .dispatch(|| cx.simulate_click(position, Modifiers::none()));
}

const MOUSE_TOOLS: [Tool; 4] = [
    Tool::Note,
    Tool::Text,
    Tool::Draw,
    Tool::Shape(Figure::Rectangle),
];

/// Moves the mouse to an empty place, drags from there and says whether that placed or drew
/// something, after checking that the cursor promised the same.
fn mouse_uses(tool: Tool, view: &Entity<Viewer>, cx: &mut VisualTestContext) -> bool {
    let from = at(view, cx, 0.45, 0.2);
    let to = from + point(px(50.), px(20.));
    cx.simulate_mouse_move(from, None, Modifiers::none());
    let promised = cx.read(|cx| {
        let viewer = view.read(cx);
        let cursor = viewer.page_cursor_at(from, cx);
        let used = viewer.tool_in_hand(cx) == Some(tool);
        assert_eq!(cursor == tool.cursor(), used, "{tool:?}: {cursor:?}");
        used
    });
    let before = cx.read(|cx| view.read(cx).edit_snapshot().unwrap().1.live().count());
    cx.simulate_mouse_down(from, Left, Modifiers::none());
    cx.simulate_mouse_move(to, Left, Modifiers::none());
    cx.simulate_mouse_up(to, Left, Modifiers::none());
    cx.run_until_parked();
    let used = cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.editor.tool, Some(tool), "tools stay on in this mode");
        viewer.editor.composing() || viewer.edit_snapshot().unwrap().1.live().count() > before
    });
    assert_eq!(
        used, promised,
        "{tool:?}: the cursor promised something else"
    );
    used
}

#[gpui::test]
fn tablet_mode_without_a_pen_leaves_every_tool_to_the_mouse(cx: &mut gpui::TestAppContext) {
    for tool in MOUSE_TOOLS {
        let (dir, view, cx) = editable_tab("tablet-no-pen", cx);
        tablet_mode(&view, cx, tool);
        assert!(mouse_uses(tool, &view, cx), "{tool:?}");
        let _ = fs::remove_dir_all(dir);
    }
}

#[gpui::test]
fn the_mouse_gives_way_to_a_pen_until_it_chooses_a_tool(cx: &mut gpui::TestAppContext) {
    use evb_pointer::{PointerSample, Source};
    for tool in MOUSE_TOOLS {
        let (dir, view, cx) = editable_tab("tablet-gives-way", cx);
        tablet_mode(&view, cx, tool);
        let blank = at(&view, cx, 0.45, 0.2);
        pen_touch(blank, cx);
        assert!(!mouse_uses(tool, &view, cx), "{tool:?}: the pen has it");
        // The pen still has the tool: its button lights up again with the pen over the page.
        PointerSample::new(Source::Pen)
            .dispatch(|| cx.simulate_mouse_move(blank, None, Modifiers::none()));
        cx.read(|cx| assert_eq!(view.read(cx).tool_in_hand(cx), Some(tool)));
        // One press on the button, which the mouse sees as off, gives the tool to the mouse.
        cx.simulate_mouse_move(blank, None, Modifiers::none());
        cx.read(|cx| assert_eq!(view.read(cx).tool_in_hand(cx), None));
        view.update_in(cx, |viewer, _, cx| viewer.arm(tool, cx));
        cx.run_until_parked();
        assert!(mouse_uses(tool, &view, cx), "{tool:?}: chosen again");
        let _ = fs::remove_dir_all(dir);
    }
}

#[gpui::test]
fn choosing_the_same_tool_without_moving_the_mouse_after_a_pen_touch(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("tablet-shortcut", cx);
    tablet_mode(&view, cx, Tool::Note);
    pen_touch(at(&view, cx, 0.45, 0.2), cx);
    view.update_in(cx, |viewer, _, cx| viewer.arm(Tool::Note, cx));
    cx.run_until_parked();
    assert!(mouse_uses(Tool::Note, &view, cx));
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_pen_changes_nothing_for_the_mouse_without_tablet_mode(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::{PreferenceEdit, Settings};
    let (dir, view, cx) = editable_tab("tablet-off", cx);
    cx.update(|_, cx| {
        Settings::set_preference(PreferenceEdit::AnnotationKeepActive(true), cx);
        view.update(cx, |viewer, cx| viewer.arm(Tool::Draw, cx));
    });
    cx.run_until_parked();
    let blank = at(&view, cx, 0.45, 0.2);
    evb_pointer::PointerSample::new(evb_pointer::Source::Pen)
        .dispatch(|| cx.simulate_click(blank, Modifiers::none()));
    assert!(mouse_uses(Tool::Draw, &view, cx));
    let _ = fs::remove_dir_all(dir);
}

/// The one of Hand, Text selection and Note that the toolbar marks.
fn marked(view: &Entity<Viewer>, cx: &mut VisualTestContext) -> &'static str {
    use crate::shell::{catalog::Command, commands::Action};
    cx.update(|window, cx| {
        let focus = view.read(cx).visual_focus_state(window, cx);
        let on: Vec<_> = [Command::DragMode, Command::TextSelect, Command::QuickNote]
            .map(Action::Reader)
            .into_iter()
            .filter(|action| action.state(focus).selected)
            .map(|action| action.descriptor().0)
            .collect();
        assert_eq!(on.len(), 1, "exactly one is marked: {on:?}");
        on[0]
    })
}

fn toolbar(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
    let viewer = view.clone();
    cx.update(|window, cx| {
        window.replace_root(cx, |window, cx| {
            crate::viewport::chrome::ChromeViewerHost::new(viewer, window, cx)
        });
    });
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn button_named(id: &'static str, cx: &mut VisualTestContext) -> gpui::Bounds<Pixels> {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.debug_bounds(id).expect(id)
}

#[gpui::test]
fn a_tool_that_ends_gives_back_the_pointer_the_reader_chose(cx: &mut gpui::TestAppContext) {
    use crate::shell::{catalog::Command, commands::Action};
    let [hand, text, note] = [Command::DragMode, Command::TextSelect, Command::QuickNote]
        .map(|command| Action::Reader(command).descriptor().0);
    let (dir, view, cx) = editable_tab("pointer-back", cx);
    toolbar(&view, cx);
    for resting in [hand, text] {
        let click = |id, cx: &mut VisualTestContext| {
            let at = button_named(id, cx).center();
            cx.simulate_click(at, Modifiers::none());
            cx.run_until_parked();
        };
        click(resting, cx);
        assert_eq!(marked(&view, cx), resting);
        // The same button five times.
        for expected in [note, resting, note, resting, note] {
            click(note, cx);
            assert_eq!(marked(&view, cx), expected);
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(marked(&view, cx), resting, "Escape");
        // From one tool to another, then off.
        for tool in [Tool::Highlight, Tool::Draw, Tool::Draw] {
            view.update_in(cx, |viewer, _, cx| viewer.arm(tool, cx));
        }
        assert_eq!(marked(&view, cx), resting, "off after a change of tool");
        // A note is placed.
        click(note, cx);
        let blank = at(&view, cx, 0.45, 0.2);
        cx.simulate_click(blank, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).editor.composing()));
        assert_eq!(marked(&view, cx), resting, "placed");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(marked(&view, cx), resting, "closed");
    }
    let _ = fs::remove_dir_all(dir);
}

/// One use of the page at a time: what the reader chooses ends what was on.
#[gpui::test]
fn only_one_mode_takes_the_presses_on_a_page(cx: &mut gpui::TestAppContext) {
    use crate::shell::{catalog::Command, commands::Action};
    const NOTHING: (bool, bool, bool) = (false, false, false);
    let hand = Action::Reader(Command::DragMode).descriptor().0;
    let (dir, view, cx) = editable_tab("one-mode", cx);
    toolbar(&view, cx);
    let choose = |action: Action, cx: &mut VisualTestContext| {
        view.update_in(cx, |viewer, window, cx| {
            viewer.platform(action, window, cx);
        });
        cx.run_until_parked();
    };
    // A tool, Zoom to Area, Capture.
    let on = |cx: &mut VisualTestContext| {
        cx.read(|cx| {
            let viewer = view.read(cx);
            (
                viewer.editor.tool.is_some(),
                viewer.area.is_some(),
                viewer.capture.active(),
            )
        })
    };
    let capture = Action::Reader(Command::CaptureRegion);
    choose(Action::Reader(Command::DragMode), cx);
    for tool in MOUSE_TOOLS.map(Tool::action) {
        for (action, expected) in [
            (tool, (true, false, false)),
            (Action::ZoomToArea, (false, true, false)),
            (tool, (true, false, false)),
            (capture, (false, false, true)),
            (tool, (true, false, false)),
            (capture, (false, false, true)),
            (Action::ZoomToArea, (false, true, false)),
            (capture, (false, false, true)),
        ] {
            choose(action, cx);
            assert_eq!(on(cx), expected, "{tool:?}, then {action:?}");
        }
        choose(Action::Reader(Command::DragMode), cx);
        assert_eq!(on(cx), NOTHING);

        // With the tool on, Zoom to Area zooms once. Nothing is placed or drawn.
        choose(tool, cx);
        choose(Action::ZoomToArea, cx);
        let count = |cx: &mut VisualTestContext| {
            cx.read(|cx| view.read(cx).edit_snapshot().unwrap().1.live().count())
        };
        let (before, zoom) = (count(cx), cx.read(|cx| view.read(cx).zoom));
        let from = at(&view, cx, 0.3, 0.1);
        let to = from + point(px(120.), px(90.));
        cx.simulate_mouse_down(from, Left, Modifiers::none());
        cx.simulate_mouse_move(to, Left, Modifiers::none());
        cx.simulate_mouse_up(to, Left, Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            assert_ne!(view.read(cx).zoom, zoom, "{tool:?}");
            assert!(!view.read(cx).editor.composing());
        });
        assert_eq!(count(cx), before);
        assert_eq!(on(cx), NOTHING, "one use");
        assert_eq!(marked(&view, cx), hand);
        choose(Action::Reader(Command::FitWidth), cx);
    }
    // Crop draws its own area, and scan cleanup has its own tools.
    for other in [Command::Crop, Command::ScanCleanup] {
        for mode in [Action::Reader(Command::QuickNote), Action::ZoomToArea] {
            choose(mode, cx);
            assert_ne!(on(cx), NOTHING);
            choose(Action::Reader(other), cx);
            assert_eq!(on(cx), NOTHING, "{mode:?}, then {other:?}");
            view.update_in(cx, |viewer, window, cx| {
                if viewer.scan_open() {
                    viewer.toggle_scan(window, cx);
                }
                viewer.dismiss(window, cx);
            });
            cx.run_until_parked();
        }
    }
    // So does a picture, and the Hand is there again when it is given up.
    choose(Action::ZoomToArea, cx);
    let mut png = Vec::new();
    image::RgbaImage::new(40, 20)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    view.update_in(cx, |viewer, _, cx| viewer.arm(Tool::Note, cx));
    view.update_in(cx, |viewer, _, cx| {
        viewer.place_image(png, cx);
        assert!(viewer.editor.image.is_some());
    });
    assert_eq!(on(cx), NOTHING);
    assert_ne!(
        marked(&view, cx),
        hand,
        "a press beside the picture accepts it"
    );
    view.update_in(cx, |viewer, _, cx| viewer.finish_image(false, cx));
    assert_eq!(marked(&view, cx), hand);
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_whole_toolbar_height_presses_a_button_and_only_there(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("toolbar-height", cx);
    toolbar(&view, cx);
    let bar = button_named("reader-toolbar", cx);
    let note = button_named("quick-note", cx);
    let text = button_named("text-select", cx);
    assert_eq!(note.size.height, px(36.), "the button looks as before");
    assert!(note.top() - bar.top() > px(3.));
    let armed = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.read(|cx| view.read(cx).editor.tool.is_some())
    };
    let x = note.center().x;
    let check_fill = |cx: &mut VisualTestContext, y, on| {
        use crate::shell::{settings::Settings, theme::Theme};
        cx.simulate_mouse_move(point(x, y), None, Modifiers::none());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let colors = Theme::new(cx.global::<Settings>().active.dark).bar;
            let fill = if on { colors.on_hover } else { colors.hover };
            let center = note.scale(window.scale_factor()).center();
            assert!(
                window
                    .painted_quads()
                    .iter()
                    .any(|quad| quad.bounds.contains(&center)
                        && quad.background == gpui::solid_background(fill)),
                "toolbar fill at {y:?}, on={on}"
            );
        });
    };
    for y in [bar.top() + px(0.5), bar.bottom() - px(2.)] {
        check_fill(cx, y, false);
        cx.simulate_click(point(x, y), Modifiers::none());
        assert!(armed(cx), "a press at {y:?} is on the button");
        check_fill(cx, y, true);
        cx.simulate_click(point(x, y), Modifiers::none());
        assert!(!armed(cx), "and is one press, not two");
    }
    // Between the buttons the bar stays free.
    let gap = (text.right() + note.left()) / 2.;
    cx.simulate_click(point(gap, bar.top() + px(0.5)), Modifiers::none());
    assert!(!armed(cx));
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn tablet_mouse_moves_a_shape_without_using_or_disarming_the_pen_tool(
    cx: &mut gpui::TestAppContext,
) {
    for tool in [
        Tool::Draw,
        Tool::Shape(Figure::Line),
        Tool::Note,
        Tool::Text,
    ] {
        let (dir, view, cx) = editable_tab("tablet-mouse", cx);
        let p = saved_square(&view, cx);
        tablet_mode(&view, cx, tool);
        let delta = point(px(50.), px(20.));
        let blank = at(&view, cx, 0.45, 0.2);
        pen_touch(blank, cx);
        cx.simulate_mouse_down(blank, Left, Modifiers::none());
        cx.simulate_mouse_move(blank + delta, Left, Modifiers::none());
        cx.simulate_mouse_up(blank + delta, Left, Modifiers::none());
        clean(&view, cx);
        cx.simulate_mouse_down(p, Left, Modifiers::none());
        cx.simulate_mouse_move(p + delta, Left, Modifiers::none());
        cx.simulate_mouse_up(p + delta, Left, Modifiers::none());
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.editor.tool, Some(tool));
            assert_eq!(viewer.editor.selected(), Some(ID));
            assert!(!viewer.editor.composing());
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            assert_eq!(edits.live().count(), 1);
            assert!(
                edits.get(ID).unwrap().fields["rect"]["left"]
                    .as_f64()
                    .unwrap()
                    > 0.1
            );
            assert!(edits.undo() && !edits.dirty());
        });
        let _ = fs::remove_dir_all(dir);
    }
}

#[gpui::test]
fn carrying_an_annotation_at_the_edge_scrolls_only_its_page_until_release(
    cx: &mut gpui::TestAppContext,
) {
    use std::time::Duration;
    let (dir, view, cx) = editable_tab("annotation-edge-scroll", cx);
    let start = saved_square(&view, cx);
    view.update(cx, |viewer, cx| {
        viewer.zoom_to(
            crate::viewport::Zoom::Manual(4.),
            (
                f64::from(f32::from(start.x) - viewer.origin.0),
                f64::from(f32::from(start.y) - viewer.origin.1),
            ),
        );
        cx.notify();
    });
    cx.run_until_parked();
    let start = at(&view, cx, 0.1, 0.2);
    let (edge, before, no_scroll_top) = cx.read(|cx| {
        let viewer = view.read(cx);
        let doc = viewer.document.as_ref().unwrap();
        let bounds = doc.text.placement(1).unwrap().bounds;
        let edge = point(start.x, px(viewer.origin.1 + viewer.viewport.1 as f32 - 6.));
        assert!(bounds.bottom_right().y > edge.y + px(64.));
        let marker = |p| {
            crate::pilot_edit::geometry::marker_point(
                doc.pages[0],
                doc.text.pdf_point_on(1, p).unwrap(),
            )
        };
        (
            edge,
            viewer.scroll.top,
            0.1 + marker(edge)[1] - marker(start)[1],
        )
    });
    cx.simulate_mouse_down(start, Left, Modifiers::none());
    cx.simulate_mouse_move(edge, Left, Modifiers::none());
    cx.run_until_parked();
    // No additional pointer movement. The held edge drag drives the scroll.
    for _ in 0..8 {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
    }
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(
            viewer.scroll.top > before + 24.,
            "stationary edge drag did not scroll"
        );
        assert_eq!(viewer.page, 1);
    });
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let old = viewer
                .document
                .as_ref()
                .unwrap()
                .text
                .placement(1)
                .unwrap()
                .bounds;
            let prior = viewer.editor.carry.as_ref().unwrap().last;
            assert!(viewer.tick_carry_scroll(cx));
            let carry = viewer.editor.carry.as_ref().unwrap();
            assert!(carry.last[1] > prior[1] + 1e-6);
            let expected = 0.1 + carry.last[1] - carry.start[1];
            assert_eq!(
                viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .text
                    .placement(1)
                    .unwrap()
                    .bounds,
                old
            );
            assert!(viewer.release_annotation(edge, false, window, cx));
            let (_, edits) = viewer.edit_snapshot().unwrap();
            let top = edits.get(ID).unwrap().fields["rect"]["top"]
                .as_f64()
                .unwrap();
            assert!(
                (top - expected).abs() < 1e-6,
                "release regressed to stale frame: {top} vs {expected}"
            );
        })
    });
    cx.run_until_parked();
    let settled = cx.read(|cx| {
        let viewer = view.read(cx);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        let moved = edits.get(ID).unwrap();
        assert!(
            moved.fields["rect"]["top"].as_f64().unwrap() > no_scroll_top,
            "drop must include the newly revealed page space"
        );
        viewer.scroll.top
    });
    for _ in 0..4 {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
    }
    cx.read(|cx| {
        assert_eq!(
            view.read(cx).scroll.top,
            settled,
            "release stops autoscroll"
        )
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn resizing_a_corner_handle_at_the_edge_scrolls_both_ways_and_stops_on_release(
    cx: &mut gpui::TestAppContext,
) {
    use std::time::Duration;
    let (dir, view, cx) = editable_tab("resize-corner-edge-scroll", cx);
    let anchor = saved_square(&view, cx);
    view.update(cx, |viewer, cx| {
        viewer.zoom_to(
            crate::viewport::Zoom::Manual(4.),
            (
                f64::from(f32::from(anchor.x) - viewer.origin.0),
                f64::from(f32::from(anchor.y) - viewer.origin.1),
            ),
        );
        viewer.editor.select(Some(ID.into()));
        cx.notify();
    });
    cx.run_until_parked();
    let start = at(&view, cx, 0.3, 0.3);
    let (edge, before, no_scroll_w, no_scroll_h) = cx.read(|cx| {
        let viewer = view.read(cx);
        let doc = viewer.document.as_ref().unwrap();
        let bounds = doc.text.placement(1).unwrap().bounds;
        let edge = point(
            px(viewer.origin.0 + viewer.viewport.0 as f32 - 6.),
            px(viewer.origin.1 + viewer.viewport.1 as f32 - 6.),
        );
        assert!(bounds.bottom_right().x > edge.x + px(64.));
        assert!(bounds.bottom_right().y > edge.y + px(64.));
        let marker = |p| {
            crate::pilot_edit::geometry::marker_point(
                doc.pages[0],
                doc.text.pdf_point_on(1, p).unwrap(),
            )
        };
        (
            edge,
            viewer.scroll,
            0.2 + marker(edge)[0] - marker(start)[0],
            0.2 + marker(edge)[1] - marker(start)[1],
        )
    });
    cx.simulate_mouse_down(start, Left, Modifiers::none());
    cx.simulate_mouse_move(edge, Left, Modifiers::none());
    cx.run_until_parked();
    for _ in 0..8 {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
    }
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(
            viewer.scroll.left > before.left + 24.,
            "corner handle drag at bottom-right did not scroll horizontally"
        );
        assert!(
            viewer.scroll.top > before.top + 24.,
            "corner handle drag at bottom-right did not scroll vertically"
        );
        assert_eq!(viewer.page, 1);
    });
    cx.simulate_mouse_up(edge, Left, Modifiers::none());
    cx.run_until_parked();
    let settled = cx.read(|cx| {
        let viewer = view.read(cx);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        let rect = &edits.get(ID).unwrap().fields["rect"];
        assert!(
            rect["width"].as_f64().unwrap() > no_scroll_w,
            "corner drop must include horizontally revealed space"
        );
        assert!(
            rect["height"].as_f64().unwrap() > no_scroll_h,
            "corner drop must include vertically revealed space"
        );
        viewer.scroll
    });
    for _ in 0..4 {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
    }
    cx.read(|cx| {
        assert_eq!(view.read(cx).scroll, settled, "release stops autoscroll");
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn resizing_a_side_handle_at_the_edge_scrolls_only_its_own_axis(cx: &mut gpui::TestAppContext) {
    use std::time::Duration;
    let (dir, view, cx) = editable_tab("resize-side-edge-scroll", cx);
    let anchor = saved_square(&view, cx);
    view.update(cx, |viewer, cx| {
        viewer.zoom_to(
            crate::viewport::Zoom::Manual(4.),
            (
                f64::from(f32::from(anchor.x) - viewer.origin.0),
                f64::from(f32::from(anchor.y) - viewer.origin.1),
            ),
        );
        viewer.editor.select(Some(ID.into()));
        cx.notify();
    });
    cx.run_until_parked();
    let edge = cx.read(|cx| {
        let viewer = view.read(cx);
        let doc = viewer.document.as_ref().unwrap();
        let bounds = doc.text.placement(1).unwrap().bounds;
        let edge = point(
            px(viewer.origin.0 + viewer.viewport.0 as f32 - 6.),
            px(viewer.origin.1 + viewer.viewport.1 as f32 - 6.),
        );
        assert!(bounds.bottom_right().x > edge.x + px(64.));
        assert!(bounds.bottom_right().y > edge.y + px(64.));
        edge
    });

    // Right side handle [1, 0] dragged into the bottom-right corner must scroll
    // horizontally only, never downwards.
    let right_handle = at(&view, cx, 0.3, 0.2);
    let before = cx.read(|cx| view.read(cx).scroll);
    cx.simulate_mouse_down(right_handle, Left, Modifiers::none());
    cx.simulate_mouse_move(edge, Left, Modifiers::none());
    cx.run_until_parked();
    for _ in 0..8 {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
    }
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(
            viewer.scroll.left > before.left + 24.,
            "right side handle did not scroll horizontally"
        );
        assert_eq!(
            viewer.scroll.top, before.top,
            "right side handle must not scroll vertically near the bottom edge"
        );
    });
    cx.simulate_mouse_up(edge, Left, Modifiers::none());
    cx.run_until_parked();

    // Reset scroll back to the annotation and test bottom side handle [0, 1]
    // on a fresh square so its bottom midpoint stays at (0.2, 0.3).
    let _ = fs::remove_dir_all(dir);
    let (dir, view, cx) = editable_tab("resize-bottom-edge-scroll", cx);
    let anchor = saved_square(&view, cx);
    view.update(cx, |viewer, cx| {
        viewer.zoom_to(
            crate::viewport::Zoom::Manual(4.),
            (
                f64::from(f32::from(anchor.x) - viewer.origin.0),
                f64::from(f32::from(anchor.y) - viewer.origin.1),
            ),
        );
        viewer.editor.select(Some(ID.into()));
        cx.notify();
    });
    cx.run_until_parked();
    let edge = cx.read(|cx| {
        let viewer = view.read(cx);
        point(
            px(viewer.origin.0 + viewer.viewport.0 as f32 - 6.),
            px(viewer.origin.1 + viewer.viewport.1 as f32 - 6.),
        )
    });
    let before = cx.read(|cx| view.read(cx).scroll);
    let bottom_handle = at(&view, cx, 0.2, 0.3);
    cx.simulate_mouse_down(bottom_handle, Left, Modifiers::none());
    cx.simulate_mouse_move(edge, Left, Modifiers::none());
    cx.run_until_parked();
    for _ in 0..8 {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
    }
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(
            viewer.scroll.top > before.top + 24.,
            "bottom side handle did not scroll vertically"
        );
        assert_eq!(
            viewer.scroll.left, before.left,
            "bottom side handle must not scroll horizontally near the right edge"
        );
    });
    cx.simulate_mouse_up(edge, Left, Modifiers::none());
    cx.run_until_parked();
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn rotating_a_placed_image_at_the_edge_never_scrolls(cx: &mut gpui::TestAppContext) {
    use std::time::Duration;
    let (dir, view, cx) = editable_tab("rotate-no-edge-scroll", cx);
    let mut png = Vec::new();
    image::RgbaImage::new(40, 20)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    view.update_in(cx, |viewer, _, cx| {
        viewer.place_image(png, cx);
        let draft = viewer.editor.image.as_mut().unwrap();
        draft.fields["rect"] = json!({"left": 0.15, "top": 0.15, "width": 0.2, "height": 0.1});
        cx.notify();
    });
    cx.run_until_parked();
    let anchor = at(&view, cx, 0.15, 0.15);
    view.update(cx, |viewer, cx| {
        viewer.zoom_to(
            crate::viewport::Zoom::Manual(4.),
            (
                f64::from(f32::from(anchor.x) - viewer.origin.0),
                f64::from(f32::from(anchor.y) - viewer.origin.1),
            ),
        );
        cx.notify();
    });
    cx.run_until_parked();
    let top_center = at(&view, cx, 0.25, 0.15);
    let rotate_grip = top_center - point(px(0.), px(38.4));
    let (edge, before) = cx.read(|cx| {
        let viewer = view.read(cx);
        let doc = viewer.document.as_ref().unwrap();
        let bounds = doc.text.placement(1).unwrap().bounds;
        let edge = point(
            px(viewer.origin.0 + viewer.viewport.0 as f32 - 6.),
            px(viewer.origin.1 + viewer.viewport.1 as f32 - 6.),
        );
        assert!(bounds.bottom_right().x > edge.x + px(64.));
        assert!(bounds.bottom_right().y > edge.y + px(64.));
        (edge, viewer.scroll)
    });
    cx.simulate_mouse_down(rotate_grip, Left, Modifiers::none());
    cx.simulate_mouse_move(edge, Left, Modifiers::none());
    cx.run_until_parked();
    for _ in 0..8 {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
    }
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(
            viewer.scroll, before,
            "rotating an annotation at the window edge must never scroll"
        );
    });
    cx.simulate_mouse_up(edge, Left, Modifiers::none());
    cx.run_until_parked();
    cx.read(|cx| {
        let draft = view.read(cx).editor.image.as_ref().unwrap();
        let angle = draft.fields["rotation"].as_f64().unwrap_or(0.);
        assert!(
            angle.abs() > 1.,
            "expected rotate handle drag to rotate placed image, got {angle}"
        );
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn only_the_mouse_and_button_that_started_the_stroke_can_draw_it(cx: &mut gpui::TestAppContext) {
    use evb_pointer::{PointerSample, Source};
    use gpui::MouseButton::Right;
    let (dir, view, cx) = editable_tab("tablet-mouse-stroke", cx);
    tablet_mode(&view, cx, Tool::Draw);
    let p = at(&view, cx, 0.2, 0.2);
    let q = at(&view, cx, 0.4, 0.2);
    let other = at(&view, cx, 0.6, 0.3);
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    for source in [Source::Pen, Source::Touch] {
        PointerSample::new(source).dispatch(|| {
            cx.simulate_mouse_move(other, None, Modifiers::none());
            cx.simulate_mouse_down(other, Left, Modifiers::none());
            cx.simulate_mouse_move(other, Left, Modifiers::none());
            cx.simulate_mouse_up(other, Left, Modifiers::none());
        });
    }
    cx.simulate_mouse_down(other, Right, Modifiers::none());
    cx.simulate_mouse_move(other, Right, Modifiers::none());
    cx.simulate_mouse_up(other, Right, Modifiers::none());
    clean(&view, cx);
    cx.simulate_mouse_move(q, Left, Modifiers::none());
    cx.simulate_mouse_up(q, Left, Modifiers::none());
    cx.read(|cx| {
        let (_, mut edits) = view.read(cx).edit_snapshot().unwrap();
        let ink = edits.live().next().unwrap();
        let path = ink.fields["strokes"][0].as_array().unwrap();
        assert_eq!(path.len(), 2);
        for (point, x) in path.iter().zip([0.2, 0.4]) {
            assert!((point["x"].as_f64().unwrap() - x).abs() < 0.001);
            assert!((point["y"].as_f64().unwrap() - 0.2).abs() < 0.001);
        }
        assert!(edits.undo() && !edits.dirty());
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn scrolling_and_pinching_under_a_stationary_press_leave_a_dot(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("tablet-wheel-dot", cx);
    tablet_mode(&view, cx, Tool::Draw);
    let p = at(&view, cx, 0.2, 0.2);
    view.update_in(cx, |viewer, _, cx| {
        viewer.zoom_to(
            crate::viewport::Zoom::Manual(4.),
            (
                f64::from(f32::from(p.x) - viewer.origin.0),
                f64::from(f32::from(p.y) - viewer.origin.1),
            ),
        );
        cx.notify();
    });
    cx.run_until_parked();
    let p = at(&view, cx, 0.2, 0.2);
    let wheel = || ScrollEvent {
        position: p,
        delta: ScrollDelta::Pixels(point(px(0.), px(-30.))),
        touch_phase: gpui::TouchPhase::Started,
        ..Default::default()
    };
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    cx.simulate_event(wheel());
    cx.simulate_event(ScrollEvent {
        source: gpui::ScrollSource::Touch,
        touch_phase: gpui::TouchPhase::Moved,
        ..wheel()
    });
    cx.simulate_event(gpui::PinchEvent {
        position: p,
        delta: 0.25,
        ..Default::default()
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(at(&view, cx, 0.2, 0.2), p);
    cx.simulate_mouse_up(p, Left, Modifiers::none());
    cx.read(|cx| {
        let (_, mut edits) = view.read(cx).edit_snapshot().unwrap();
        let ink = edits.live().next().unwrap();
        let path = ink.fields["strokes"][0].as_array().unwrap();
        assert_eq!(path.len(), 2);
        for axis in ["x", "y"] {
            assert!(
                (path[0][axis].as_f64().unwrap() - path[1][axis].as_f64().unwrap()).abs() < 0.001
            );
        }
        assert!(edits.undo() && !edits.dirty());
    });
    cx.simulate_event(wheel());
    cx.run_until_parked();
    assert_ne!(at(&view, cx, 0.2, 0.2), p, "scrolling resumes after lift");
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn mouse_swatch_recolors_the_shape_and_keeps_the_pens_ink(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::Settings;
    let (dir, view, cx) = editable_tab("tablet-mouse-swatch", cx);
    let p = saved_square(&view, cx);
    tablet_mode(&view, cx, Tool::Draw);
    pen_touch(at(&view, cx, 0.45, 0.2), cx);
    let ink = cx.read(|cx| {
        cx.global::<Settings>()
            .active
            .annotation_styles
            .ink_color
            .clone()
    });
    cx.simulate_click(p, Modifiers::none());
    cx.simulate_mouse_down(p, gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(p, gpui::MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    let swatch = cx
        .debug_bounds("menu-swatch-4")
        .expect("annotation colours");
    cx.simulate_click(swatch.center(), Modifiers::none());
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        assert_eq!(edits.get(ID).unwrap().fields["strokeColor"], "#22c55e");
        assert_eq!(viewer.current_color(cx), Some("#22c55e"));
        assert_eq!(viewer.editor.tool, Some(Tool::Draw));
        assert_eq!(
            cx.global::<Settings>().active.annotation_styles.ink_color,
            ink
        );
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn tablet_tip_keeps_coalesced_samples_over_a_shape_despite_palm_contact(
    cx: &mut gpui::TestAppContext,
) {
    use evb_pointer::{PointerSample, Source};
    let (dir, view, cx) = editable_tab("tablet-pen", cx);
    saved_square(&view, cx);
    tablet_mode(&view, cx, Tool::Draw);
    let p = at(&view, cx, 0.2, 0.2);
    let q = at(&view, cx, 0.4, 0.2);
    let palm = at(&view, cx, 0.6, 0.3);
    PointerSample::new(Source::Pen).dispatch(|| cx.simulate_mouse_down(p, Left, Modifiers::none()));
    #[cfg(not(target_os = "macos"))]
    {
        let top = cx.read(|cx| view.read(cx).scroll.top);
        cx.simulate_event(ScrollEvent {
            position: palm,
            delta: ScrollDelta::Pixels(point(px(0.), px(-35.))),
            source: gpui::ScrollSource::Touch,
            ..Default::default()
        });
        cx.read(|cx| assert_eq!(view.read(cx).scroll.top, top));
    }
    PointerSample::new(Source::Touch).dispatch(|| {
        cx.simulate_mouse_down(palm, Left, Modifiers::none());
        cx.simulate_mouse_move(palm, Left, Modifiers::none());
        cx.simulate_mouse_up(palm, Left, Modifiers::none());
    });
    let a = at(&view, cx, 0.25, 0.18);
    let b = at(&view, cx, 0.3, 0.23);
    let mut pen = PointerSample::new(Source::Pen);
    pen.coalesced = [a, b, q].map(|p| [p.x.into(), p.y.into()]).to_vec();
    pen.dispatch(|| cx.simulate_mouse_move(q, Left, Modifiers::none()));
    // Capture can be lost on lift before GPUI delivers the up event.
    PointerSample::new(Source::Pen).dispatch(|| {
        cx.simulate_mouse_move(q, None, Modifiers::none());
        cx.simulate_mouse_up(q, Left, Modifiers::none());
    });
    cx.read(|cx| {
        let (_, mut edits) = view.read(cx).edit_snapshot().unwrap();
        let ink = edits.live().find(|e| e.fields["tool"] == "draw").unwrap();
        let path = ink.fields["strokes"][0].as_array().unwrap();
        assert_eq!(path.len(), 4);
        for (pt, x) in path.iter().zip([0.2, 0.25, 0.3, 0.4]) {
            assert!((pt["x"].as_f64().unwrap() - x).abs() < 0.001);
        }
        assert!(edits.undo() && !edits.dirty());
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_pen_takes_over_from_touch_and_a_palm_cannot_zoom_its_page(cx: &mut gpui::TestAppContext) {
    use evb_pointer::{PointerSample, Source};
    let (dir, view, cx) = editable_tab("tablet-touch", cx);
    tablet_mode(&view, cx, Tool::Draw);
    let palm = at(&view, cx, 0.5, 0.15);
    let p = at(&view, cx, 0.15, 0.15);
    let q = at(&view, cx, 0.3, 0.2);
    let zoom = || gpui::PinchEvent {
        position: palm,
        delta: 0.25,
        ..Default::default()
    };
    let scale = |cx: &VisualTestContext| {
        cx.read(|cx| {
            let viewer = view.read(cx);
            viewer.scale(viewer.viewport)
        })
    };
    let initial = scale(cx);
    PointerSample::new(Source::Touch).dispatch(|| {
        cx.simulate_mouse_down(palm, Left, Modifiers::none());
        cx.simulate_mouse_move(q, Left, Modifiers::none());
    });
    PointerSample::new(Source::Pen).dispatch(|| cx.simulate_mouse_down(p, Left, Modifiers::none()));
    cx.simulate_event(zoom());
    assert_eq!(scale(cx), initial);
    PointerSample::new(Source::Pen).dispatch(|| cx.simulate_mouse_up(q, Left, Modifiers::none()));
    cx.simulate_event(zoom());
    assert!(scale(cx) > initial);
    cx.read(|cx| {
        let (_, edits) = view.read(cx).edit_snapshot().unwrap();
        assert_eq!(edits.live().count(), 1);
        let path = &edits.live().next().unwrap().fields["strokes"][0];
        assert!((path[0]["x"].as_f64().unwrap() - 0.15).abs() < 0.001);
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn dragging_the_note_window_keeps_the_page_and_the_annotation_still(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("note-window", cx);
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.arm(Tool::Note, cx)));
    cx.run_until_parked();
    let page = at(&view, cx, 0.2, 0.2);
    cx.simulate_click(page, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        at(&view, cx, 0.2, 0.2),
        page,
        "opening the note must not move the page"
    );
    cx.simulate_input("שלום ܫܠܡܐ سلام");
    let title = |cx: &VisualTestContext| {
        cx.read(|cx| {
            view.read(cx)
                .edit_buttons
                .iter()
                .find(|(name, _)| *name == "note-title")
                .map(|(_, bounds)| bounds.center())
        })
    };
    let before = cx.read(|cx| view.read(cx).note_draft(cx).unwrap());
    let grip = title(cx).expect("draggable title over the page");
    let to = grip + point(px(32.), px(44.));
    cx.simulate_mouse_down(grip, Left, Modifiers::none());
    cx.simulate_mouse_move(to, Left, Modifiers::none());
    cx.simulate_mouse_up(to, Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(title(cx), Some(to));
    assert_eq!(
        cx.read(|cx| view.read(cx).note_draft(cx)),
        Some(before.clone())
    );
    assert_eq!(at(&view, cx, 0.2, 0.2), page);
    clean(&view, cx);
    for target in [3, 1] {
        view.update(cx, |viewer, cx| {
            viewer.jump(target);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            title(cx).is_some(),
            target == 1,
            "only shown over its own page"
        );
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.note_draft(cx).is_none());
            assert_eq!(
                viewer.editor.snapshots(cx).collect::<Vec<_>>(),
                std::slice::from_ref(&before)
            );
        });
    }
    let _ = fs::remove_dir_all(dir);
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
    cx.run_until_parked();
    let empty = cx.debug_bounds("label-editor").expect("editor on the page");
    cx.simulate_input("Drag-sized label");
    cx.run_until_parked();
    let frame = cx.debug_bounds("label-editor").expect("editor on the page");
    assert_eq!(p, at(&view, cx, 0.15, 0.2), "the editor moved the page");
    assert!((frame.left() - p.x).abs() < px(1.) && (frame.top() - p.y).abs() < px(1.));
    assert!((frame.right() - q.x).abs() < px(1.));
    cx.simulate_click(frame.center(), Modifiers::none());
    cx.read(|cx| {
        assert_eq!(
            view.read(cx).note_draft(cx).unwrap().text,
            "Drag-sized label"
        )
    });
    cx.simulate_keystrokes("end");
    for _ in 0..6 {
        cx.simulate_keystrokes("enter");
        cx.simulate_input("line");
    }
    cx.run_until_parked();
    let taller = cx.debug_bounds("label-editor").unwrap();
    let text = cx.read(|cx| view.read(cx).note_draft(cx).unwrap().text);
    assert_eq!(text, "Drag-sized label\nline\nline\nline\nline\nline\nline");
    assert!((taller.size.width - frame.size.width).abs() < px(1.));
    // The first sentence may itself wrap. Each additional line adds 1.35 em.
    let six_lines = empty.size.height * (6. * 1.35 / 1.65);
    assert!((taller.size.height - frame.size.height - six_lines).abs() < px(3.));
    view.update(cx, |v, cx| {
        v.scroll_by(0., 38.);
        cx.notify();
    });
    cx.run_until_parked();
    let moved = cx.debug_bounds("label-editor").unwrap();
    assert!(moved.top() < taller.top());
    assert!((moved.top() - at(&view, cx, 0.15, 0.2).y).abs() < px(1.));
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

fn reopen_label(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let row = serde_json::from_value(json!({
                "kind":"text-box","identity":{"id":"caption","pdfRef":"42 0 R"},
                "pageIndex":0,"revision":1,"persistedRevision":1,"deleted":false,
                "text":"Original","fontSize":14,"color":"#111827","rotation":0,
                "rect":{"left":0.2,"top":0.15,"width":0.5,"height":0.06}
            }))
            .unwrap();
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.import(vec![row], "rev-1").unwrap();
            viewer.commit_edits(edits, cx);
            viewer.editor.select(Some("caption".into()));
            assert!(viewer.edit_selected(window, cx));
        });
    });
    cx.run_until_parked();
}

fn drop_label(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.cancel_note(window, cx)));
}

fn drag_label(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
    cx.simulate_mouse_down(from, Left, Modifiers::none());
    cx.simulate_mouse_move(to, Left, Modifiers::none());
    cx.simulate_mouse_up(to, Left, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn label_grips_move_and_resize_without_leaving_the_field(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("draft-label-grips", cx);
    cx.simulate_accessibility_activation();
    reopen_label(&view, cx);
    cx.simulate_input(" draft");
    cx.run_until_parked();
    let bounds = |cx: &mut VisualTestContext| cx.debug_bounds("label-editor").unwrap();
    let before = bounds(cx);
    let grip = cx.debug_bounds("label-move").expect("move grip").center();
    assert!(grip.y < before.top());
    let delta = point(px(22.), px(35.));
    cx.simulate_mouse_down(grip, Left, Modifiers::none());
    cx.simulate_mouse_move(grip + delta, Left, Modifiers::none());
    cx.run_until_parked();
    let moved = bounds(cx);
    assert!((moved.left() - before.left() - delta.x).abs() < px(1.));
    assert!((moved.top() - before.top() - delta.y).abs() < px(1.));
    cx.simulate_mouse_up(grip + delta, Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(bounds(cx), moved);
    let right = point(moved.right(), moved.center().y);
    drag_label(cx, right, right - point(moved.size.width * 0.3, px(0.)));
    let wrapped = bounds(cx);
    assert!((wrapped.size.width - before.size.width * 0.7).abs() < px(1.));
    cx.read(|cx| {
        let note = view.read(cx).note_draft(cx).unwrap();
        assert_eq!(note.label_field("fontSize").unwrap().as_f64(), Some(14.));
    });
    let end = wrapped.bottom_right();
    drag_label(cx, end, end + (end - wrapped.origin) * 0.25);
    let scaled = bounds(cx);
    assert!((scaled.size.width - wrapped.size.width * 1.25).abs() < px(1.));
    assert!((scaled.size.height - wrapped.size.height * 1.25).abs() < px(1.));
    cx.simulate_input("!");
    cx.update(|window, cx| {
        let viewer = view.read(cx);
        assert!(viewer.editor.draft_focus(cx).unwrap().is_focused(window));
        let note = viewer.note_draft(cx).unwrap();
        assert_eq!(note.text, "Original draft!");
        assert!((note.label_field("fontSize").unwrap().as_f64().unwrap() - 17.5).abs() < 0.05);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        assert_eq!(edits.get("caption").unwrap().fields["text"], "Original");
        assert!(!edits.can_undo());
        assert_eq!(
            viewer.document.as_ref().unwrap().changed_pages[&1].0["edits"]["entries"][0]["action"],
            "delete"
        );
    });
    drop_label(&view, cx);
    cx.run_until_parked();
    assert!(cx.debug_bounds("label-move").is_none());
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn label_grips_follow_a_new_field_on_all_eight_edges_and_corners(cx: &mut gpui::TestAppContext) {
    use evb_pointer::{PointerSample, Source};
    let (dir, view, cx) = editable_tab("new-label-grips", cx);
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.arm(Tool::Text, cx)));
    cx.run_until_parked();
    let start = at(&view, cx, 0.25, 0.16);
    // Place it with the pen and pick up a handle with the mouse.
    PointerSample::new(Source::Pen).dispatch(|| {
        drag_label(cx, start, start + point(px(150.), px(0.)));
    });
    cx.simulate_input("New");
    cx.run_until_parked();
    let label = |cx: &VisualTestContext| cx.read(|cx| view.read(cx).note_draft(cx).unwrap());
    let size =
        |cx: &VisualTestContext| label(cx).label_field("fontSize").unwrap().as_f64().unwrap();
    for [x, y] in crate::pilot_edit::kinds::handles::HANDLES {
        let (x, y) = (x as f32, y as f32);
        let original = cx.debug_bounds("label-editor").unwrap();
        let half = point(
            original.size.width * 0.5 * x,
            original.size.height * 0.5 * y,
        );
        let grip = original.center() + half;
        let was = size(cx);
        drag_label(cx, grip, grip + point(px(12. * x), px(9. * y)));
        let after = cx
            .debug_bounds("label-editor")
            .expect("drag closed the field");
        assert_ne!(original, after, "handle {x},{y}");
        if x == 0. || y == 0. {
            assert_eq!(size(cx), was);
        } else {
            assert!(size(cx) > was, "handle {x},{y}");
        }
        assert_eq!(label(cx).text, "New");
    }
    clean(&view, cx);
    drop_label(&view, cx);
    cx.run_until_parked();
    assert!(cx.debug_bounds("label-editor").is_none());
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn label_grips_scale_a_selected_label_about_its_opposite_corner(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("selected-label-grips", cx);
    reopen_label(&view, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let start = at(&view, cx, 0.7, 0.21);
    let end = at(&view, cx, 0.8, 0.222);
    drag_label(cx, start, end);
    cx.read(|cx| {
        let (_, mut edits) = view.read(cx).edit_snapshot().unwrap();
        let resized = edits.get("caption").unwrap();
        let rect = crate::pilot_edit::kinds::bounds(resized).unwrap();
        assert!((rect.left - 0.2).abs() < 0.001 && (rect.top - 0.15).abs() < 0.001);
        assert!((rect.width - 0.6).abs() < 0.001 && (rect.height - 0.072).abs() < 0.001);
        assert!((resized.fields["fontSize"].as_f64().unwrap() - 16.8).abs() < 0.01);
        assert!(edits.undo() && !edits.dirty());
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn inline_label_replaces_only_the_edited_appearance_until_escape(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("inline-label-reopen", cx);
    cx.simulate_accessibility_activation();
    let start = at(&view, cx, 0.2, 0.15);
    reopen_label(&view, cx);
    let frame = cx.debug_bounds("label-editor").unwrap();
    assert_eq!(at(&view, cx, 0.2, 0.15), start, "reopening moved the page");
    assert!(
        (frame.left() - start.x).abs() < px(1.) && (frame.top() - start.y).abs() < px(1.),
        "page anchor {start:?}, editor {frame:?}"
    );
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let tree = window.debug_a11y_tree_json().unwrap();
        assert!(tree.contains("note-field") && tree.contains("Original"));
        assert!(!tree.contains("note-commit"));
        let document = view.read(cx).document.as_ref().unwrap();
        let slice = &document.changed_pages[&1].0;
        assert_eq!(slice["edits"]["entries"][0]["action"], "delete");
        assert_eq!(slice["edits"]["entries"][0]["id"], "42R");
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("label-editor").is_none());
    cx.read(|cx| {
        let viewer = view.read(cx);
        let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
        assert_eq!(edits.get("caption").unwrap().fields["text"], "Original");
        assert!(viewer.note_draft(cx).is_none());
    });
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn closing_the_tab_asks_before_committing_an_inline_label(cx: &mut gpui::TestAppContext) {
    use crate::workspace::close::{Confirmations, Decision, Scope};

    let (dir, view, cx) = editable_tab("label-close", cx);
    cx.update(|window, _| window.activate_window());
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.arm(Tool::Text, cx)));
    cx.run_until_parked();
    cx.simulate_click(at(&view, cx, 0.2, 0.15), Modifiers::none());
    cx.simulate_input("Still editing");
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            view.read(cx)
                .editor
                .draft_focus(cx)
                .unwrap()
                .is_focused(window)
        );
        view.update(cx, |viewer, cx| {
            assert_eq!(
                viewer.may_close(Scope::Tab, false, &Confirmations::default(), window, cx),
                Decision::Prompted
            );
        })
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.dialog_kind(), Some("confirm-close"));
        assert!(viewer.editor.feedback_state().is_none());
        assert!(!viewer.editor.busy());
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.dialog_kind(), None);
        assert_eq!(viewer.note_draft(cx).unwrap().text, "Still editing");
    });
    drop_label(&view, cx);
    cx.run_until_parked();
    assert!(!cx.read(|cx| view.read(cx).editor.composing()));
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_refused_draft_keeps_its_text_and_shows_the_error_without_a_strip(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("draft-refusal", cx);
    for tool in [Tool::Text, Tool::Note] {
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.arm(tool, cx)));
        cx.run_until_parked();
        cx.simulate_click(at(&view, cx, 0.2, 0.15), Modifiers::none());
        cx.simulate_input("Keep this draft");
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.editor.feedback_key_with_detail(
                    "errors.annotation.draftKept",
                    "Could not save this draft".into(),
                );
                assert_eq!(viewer.note_draft(cx).unwrap().text, "Keep this draft");
                assert!(
                    viewer
                        .collect_toasts("tab-1", &cx.entity(), cx)
                        .iter()
                        .any(|item| item.title.as_ref()
                            == cx
                                .global::<crate::shell::settings::Settings>()
                                .active
                                .strings
                                .text("errors.annotation.draftKept")
                            && item
                                .details
                                .as_ref()
                                .is_some_and(|d| d.contains("Could not save this draft"))),
                    "{tool:?} has no visible error"
                );
                viewer.cancel_note(window, cx);
            })
        });
        cx.run_until_parked();
        clean(&view, cx);
    }
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn empty_inline_label_submit_keeps_focus_and_shows_write_note_notice(
    cx: &mut gpui::TestAppContext,
) {
    use crate::shell::settings::Settings;
    let (dir, view, cx) = editable_tab("inline-label-empty-submit", cx);
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |viewer, cx| viewer.arm(Tool::Text, cx));
    });
    cx.run_until_parked();
    cx.simulate_click(at(&view, cx, 0.2, 0.15), Modifiers::none());
    cx.simulate_input("   ");
    cx.run_until_parked();
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let viewer = view.read(cx);
        assert!(viewer.editor.composing(), "draft must remain open");
        assert!(
            viewer.focus_handle(cx).is_focused(window),
            "inline draft field must keep focus after empty submit"
        );
        let expected = cx
            .global::<Settings>()
            .active
            .strings
            .text("noteWindow.writeNote");
        let toasts = viewer.collect_toasts("tab-1", &view, cx);
        assert!(
            toasts.iter().any(|item| item.title.as_ref() == expected),
            "expected writeNote toast for empty inline submit, got {:?}",
            toasts.iter().map(|t| t.title.as_ref()).collect::<Vec<_>>()
        );
    });
    let _ = fs::remove_dir_all(dir);
}

/// Places a new label on page 1 and types `text`.
fn type_label(view: &Entity<Viewer>, cx: &mut VisualTestContext, text: &str) {
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.arm(Tool::Text, cx)));
    cx.run_until_parked();
    cx.simulate_click(at(view, cx, 0.2, 0.15), Modifiers::none());
    cx.run_until_parked();
    assert!(cx.read(|cx| view.read(cx).editor.composing()));
    cx.simulate_input(text);
}

#[gpui::test]
fn an_empty_inline_label_closes_without_history(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("inline-label-empty", cx);
    for typed in ["", "  "] {
        type_label(&view, cx, typed);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.read(|cx| view.read(cx).editor.composing()));
        clean(&view, cx);
    }
    type_label(&view, cx, "");
    cx.simulate_click(at(&view, cx, 0.8, 0.22), Modifiers::none());
    cx.run_until_parked();
    assert!(!cx.read(|cx| view.read(cx).editor.composing()));
    clean(&view, cx);

    // A saved label emptied in its box is as it was after Escape.
    reopen_label(&view, cx);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a backspace"
    } else {
        "ctrl-a backspace"
    });
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| view.read(cx).note_draft(cx).unwrap().text), "");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(!viewer.editor.composing());
        let (_, edits) = viewer.edit_snapshot().unwrap();
        assert_eq!(edits.get("caption").unwrap().fields["text"], "Original");
    });
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

/// Escape goes to the writer. With no engine beside the test binary it refuses, and a refused
/// label stays open with its text; with one the text is on the page.
#[gpui::test]
fn escape_never_drops_the_text_of_an_inline_label(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let (dir, view, cx) = editable_tab("inline-label-escape", cx);
    type_label(&view, cx, "Keep this");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        let text = match viewer.note_draft(cx) {
            Some(open) => open.text,
            None => edits.live().next().unwrap().fields["text"]
                .as_str()
                .unwrap()
                .to_owned(),
        };
        assert_eq!(text, "Keep this");
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
#[ignore = "requires the matching evb-engine beside the test executable"]
fn one_undo_removes_a_label_finished_with_escape(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let (dir, view, cx) = editable_tab("inline-label-escape-undo", cx);
    type_label(&view, cx, "Keep this");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.update(cx, |viewer, cx| {
        assert!(!viewer.editor.composing());
        assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 1);
        viewer.history(false, cx);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        assert_eq!(edits.live().count(), 0);
        assert!(!edits.can_undo());
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_right_click_on_one_of_several_selected_annotations_is_about_all_of_them(
    cx: &mut gpui::TestAppContext,
) {
    use crate::viewport::{context_menu::CanvasChoice, controls::Choice};
    let (dir, view, cx) = editable_tab("menu-selection", cx);
    let [p, q] = group(&view, cx);
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let select_both = |cx: &mut VisualTestContext| {
        cx.simulate_click(p, Modifiers::none());
        cx.simulate_click(q, shift);
        cx.run_until_parked();
    };
    let open = |cx: &mut VisualTestContext| {
        cx.simulate_mouse_down(p, gpui::MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(p, gpui::MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    };
    select_both(cx);
    open(cx);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            assert_eq!(viewer.editor.selected.len(), 2);
            let names = viewer.controls.choices(cx);
            assert!(!names.contains(&"open-popup-note"));
            assert!(!names.contains(&"copy-annotation-text"));
            let green = viewer
                .controls
                .menu_choice_matching(
                    |choice| {
                        matches!(
                            choice,
                            Choice::Canvas(CanvasChoice::SetAnnotationColor {
                                color: "#22c55e",
                                ..
                            })
                        )
                    },
                    cx,
                )
                .unwrap();
            viewer.chosen(green, window, cx);
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            assert_eq!(edits.get(ID).unwrap().fields["strokeColor"], "#22c55e");
            assert_eq!(edits.get("pin").unwrap().fields["color"], "#22c55e");
            assert!(edits.undo() && !edits.dirty());
            viewer.commit_edits(edits, cx);
            let delete = viewer
                .controls
                .menu_choice_matching(
                    |choice| {
                        matches!(
                            choice,
                            Choice::Canvas(CanvasChoice::DeleteAnnotation { .. })
                        )
                    },
                    cx,
                )
                .unwrap();
            // A changed selection cannot redirect the open menu to another mark.
            viewer.editor.select(Some("marked".into()));
            viewer.chosen(delete, window, cx);
            let (_, edits) = viewer.edit_snapshot().unwrap();
            assert!(edits.get(ID).is_none() && edits.get("pin").is_none());
            assert!(edits.get("marked").is_some());
            viewer.history(false, cx);
            assert_eq!(viewer.edit_snapshot().unwrap().1.live().count(), 3);
            viewer.editor.select(Some("pin".into()));
        })
    });
    cx.run_until_parked();
    // An annotation outside the selection is still taken alone.
    open(cx);
    cx.read(|cx| assert_eq!(view.read(cx).editor.selected, [ID]));
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_menu_colour_is_for_the_annotation_while_a_tool_is_armed(cx: &mut gpui::TestAppContext) {
    use crate::{
        shell::settings::Settings,
        viewport::{context_menu::CanvasChoice, controls::Choice},
    };
    let (dir, view, cx) = editable_tab("menu-colour-armed", cx);
    let [p, _] = group(&view, cx);
    view.update_in(cx, |viewer, _, cx| viewer.arm(Tool::Highlight, cx));
    cx.simulate_mouse_down(p, gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(p, gpui::MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let tool_color = |cx: &gpui::App| {
                let settings = &cx.global::<Settings>().active;
                (
                    settings.annotation_styles.highlight_color.clone(),
                    settings.default_annotation_color.clone(),
                )
            };
            let before = tool_color(cx);
            let green = viewer
                .controls
                .menu_choice_matching(
                    |choice| {
                        matches!(
                            choice,
                            Choice::Canvas(CanvasChoice::SetAnnotationColor {
                                color: "#22c55e",
                                ..
                            })
                        )
                    },
                    cx,
                )
                .unwrap();
            viewer.chosen(green, window, cx);
            assert!(tool_color(cx) == before, "the tool keeps its colour");
            assert!(viewer.editor.tool == Some(Tool::Highlight));
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            assert_eq!(edits.get(ID).unwrap().fields["strokeColor"], "#22c55e");
            assert_eq!(edits.get("pin").unwrap().fields["color"], "#00aa00");
            assert!(edits.undo() && !edits.dirty());
        })
    });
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

fn open_annotations_panel(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
    cx.simulate_resize(gpui::size(px(1024.), px(740.)));
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |viewer, cx| {
            if !viewer.annotations_panel_open() {
                if !viewer.sides.sidebar_open() {
                    viewer.toggle_sidebar(window, cx);
                }
                viewer.show_sidebar_panel(crate::viewport::tab::Panel::Annotations, window, cx);
            }
        });
    });
    cx.run_until_parked();
}

fn style_button(view: &Entity<Viewer>, cx: &mut VisualTestContext, id: &str) {
    let button = cx
        .read(|cx| {
            view.read(cx)
                .style_buttons
                .iter()
                .find(|(name, _)| *name == id)
                .map(|(_, rect)| rect.center())
        })
        .unwrap_or_else(|| panic!("missing {id}"));
    cx.simulate_click(button, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn inline_label_style_keeps_the_draft_focused_and_changes_nothing_before_it_is_finished(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("label-style-cancel", cx);
    open_annotations_panel(&view, cx);
    reopen_label(&view, cx);
    cx.simulate_input(" draft");
    for (id, input) in [
        ("style-color-custom", "#a1b2c3"),
        ("style-width-input", "21"),
    ] {
        style_button(&view, cx, id);
        cx.simulate_input(input);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.editor.draft_focus(cx).unwrap().is_focused(window));
            assert_eq!(viewer.note_draft(cx).unwrap().text, "Original draft");
        });
    }
    cx.read(|cx| {
        let viewer = view.read(cx);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        let saved = &edits.get("caption").unwrap().fields;
        assert_eq!(saved["fontSize"], 14);
        assert_eq!(saved["color"], "#111827");
        assert!(!edits.can_undo());
        assert_eq!(viewer.current_color(cx), Some("#a1b2c3"));
        assert_eq!(viewer.style_controls(cx).unwrap().steppers[0].1.value, 21.);
    });
    drop_label(&view, cx);
    cx.run_until_parked();
    assert!(cx.read(|cx| view.read(cx).note_draft(cx).is_none()));
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn inline_label_style_resizes_a_new_label_without_changing_the_text_tool(
    cx: &mut gpui::TestAppContext,
) {
    use crate::shell::settings::Settings;
    let (dir, view, cx) = editable_tab("label-style-new", cx);
    open_annotations_panel(&view, cx);
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.arm(Tool::Text, cx)));
    cx.run_until_parked();
    cx.simulate_click(at(&view, cx, 0.2, 0.15), Modifiers::none());
    cx.simulate_input("Caption");
    cx.run_until_parked();
    let before = cx.debug_bounds("label-editor").unwrap();
    let defaults = cx.read(|cx| cx.global::<Settings>().active.annotation_styles.clone());
    style_button(&view, cx, "style-width-input");
    cx.simulate_input("32");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let after = cx.debug_bounds("label-editor").unwrap();
    assert!(after.size.height > before.size.height && after.size.width > before.size.width);
    cx.read(|cx| assert_eq!(cx.global::<Settings>().active.annotation_styles, defaults));
    drop_label(&view, cx);
    cx.run_until_parked();
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn custom_paint_keeps_valid_tool_colours_and_cancels_invalid_edits(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::Settings;
    let (dir, view, cx) = editable_tab("shape-colours", cx);
    open_annotations_panel(&view, cx);
    cx.update(|_, cx| view.update(cx, |v, cx| v.arm(Tool::Shape(Figure::Rectangle), cx)));
    cx.run_until_parked();
    for (id, input) in [
        ("style-color-custom", "#09A570"),
        ("style-fill-custom", "#e4C790"),
    ] {
        style_button(&view, cx, id);
        cx.simulate_input(input);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
    }
    style_button(&view, cx, "style-fill-custom");
    cx.simulate_input("#12");
    cx.simulate_keystrokes("enter escape");
    cx.run_until_parked();
    cx.read(|cx| {
        let styles = &cx.global::<Settings>().active.annotation_styles;
        assert_eq!(styles.shape_color.as_deref(), Some("#09a570"));
        assert_eq!(styles.shape_fill_color.as_deref(), Some("#e4c790"));
        assert_eq!(
            view.read(cx).editor.tool,
            Some(Tool::Shape(Figure::Rectangle))
        );
    });
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn changing_an_existing_fill_and_numeric_style_does_not_change_tool_defaults(
    cx: &mut gpui::TestAppContext,
) {
    use crate::shell::settings::Settings;
    let (dir, view, cx) = editable_tab("selected-colours", cx);
    open_annotations_panel(&view, cx);
    let p = saved_square(&view, cx);
    cx.simulate_click(p, Modifiers::none());
    cx.run_until_parked();
    for (id, input) in [
        ("style-fill-custom", "#a1b2C3"),
        ("style-opacity-input", "37"),
    ] {
        style_button(&view, cx, id);
        cx.simulate_input(input);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
    }
    cx.read(|cx| {
        let (_, mut edits) = view.read(cx).edit_snapshot().unwrap();
        assert_eq!(edits.get(ID).unwrap().fields["opacity"], 0.37);
        assert!(edits.undo());
        assert_eq!(edits.get(ID).unwrap().fields["fill"], "#a1b2c3");
        assert_eq!(edits.get(ID).unwrap().fields["opacity"], 1);
        assert!(edits.undo() && !edits.dirty());
        assert_eq!(
            cx.global::<Settings>().active.annotation_styles,
            Default::default()
        );
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_draw_slider_previews_until_release_and_keeps_one_percent_steps(
    cx: &mut gpui::TestAppContext,
) {
    use crate::shell::settings::Settings;
    let (dir, view, cx) = editable_tab("ink-slider", cx);
    open_annotations_panel(&view, cx);
    cx.update(|_, cx| view.update(cx, |v, cx| v.arm(Tool::Draw, cx)));
    cx.run_until_parked();
    let track = cx
        .read(|cx| {
            view.read(cx)
                .style_buttons
                .iter()
                .find(|(name, _)| *name == "style-opacity-slider")
                .map(|(_, rect)| *rect)
        })
        .expect("a continuous opacity control");
    let center = track.center();
    let end = center + point(track.size.width * 0.18, px(0.));
    cx.simulate_mouse_down(center, Left, Modifiers::none());
    cx.simulate_mouse_move(center + point(px(9.), px(0.)), Left, Modifiers::none());
    cx.simulate_mouse_move(end, Left, Modifiers::none());
    cx.read(|cx| {
        assert_eq!(
            cx.global::<Settings>().active.annotation_styles.ink_opacity,
            0.9
        )
    });
    cx.simulate_mouse_up(end, Left, Modifiers::none());
    cx.run_until_parked();
    let released = cx.read(|cx| cx.global::<Settings>().active.annotation_styles.ink_opacity);
    assert!((0.63..=0.73).contains(&released), "{released}");
    style_button(&view, cx, "style-opacity-more");
    cx.read(|cx| {
        let stepped = cx.global::<Settings>().active.annotation_styles.ink_opacity;
        assert!((stepped - released - 0.01).abs() < 1e-8);
    });
    clean(&view, cx);
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn new_ink_inherits_the_default_colour_and_its_own_saved_style(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::Settings;
    let (dir, view, cx) = editable_tab("ink-defaults", cx);
    fs::write(dir.join("settings.json"), br##"{"defaultAnnotationColor":"#123456","annotationStyles":{"inkThickness":4,"inkOpacity":0.61}}"##).unwrap();
    cx.update(|_, cx| {
        cx.set_global(Settings::load(Some(&dir)));
        view.update(cx, |viewer, cx| viewer.arm(Tool::Draw, cx));
    });
    cx.run_until_parked();
    let p = at(&view, cx, 0.2, 0.2);
    let q = p + point(px(90.), px(10.));
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    cx.simulate_mouse_move(q, Left, Modifiers::none());
    cx.simulate_mouse_up(q, Left, Modifiers::none());
    cx.read(|cx| {
        let (_, edits) = view.read(cx).edit_snapshot().unwrap();
        let ink = edits.live().next().unwrap();
        assert_eq!(ink.fields["strokeColor"], "#123456");
        assert_eq!(ink.fields["strokeWidth"], 4.);
        assert_eq!(ink.fields["opacity"], 0.61);
    });
    let _ = fs::remove_dir_all(dir);
}

/// Stable gives every tool the new default as the next document opens. Here it counts at once.
#[gpui::test]
fn a_new_default_colour_reaches_tools_that_had_their_own(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::{PreferenceEdit, Settings};
    let (dir, view, cx) = editable_tab("default-colour", cx);
    let tools = [
        Tool::Highlight,
        Tool::Underline,
        Tool::StrikeOut,
        Tool::Squiggly,
        Tool::Draw,
        Tool::Shape(Figure::Rectangle),
    ];
    cx.update(|_, cx| {
        cx.set_global(Settings::load(Some(&dir)));
        view.update(cx, |viewer, cx| {
            for tool in tools.into_iter().chain([Tool::Note, Tool::Text]) {
                viewer.arm(tool, cx);
                viewer.pick_color("#ef4444", cx);
            }
        });
        Settings::set_preference(PreferenceEdit::DefaultAnnotationColor("#3b82f6".into()), cx);
    });
    cx.run_until_parked();
    // The choice holds after a restart as well.
    cx.update(|_, cx| cx.set_global(Settings::load(Some(&dir))));
    cx.read(|cx| {
        let viewer = view.read(cx);
        for tool in tools {
            assert_eq!(
                viewer.tool_style(tool.action(), cx).0,
                "#3b82f6",
                "{tool:?}"
            );
        }
        // Notes and text boxes have colours of their own in Stable too.
        for tool in [Tool::Note, Tool::Text] {
            assert_eq!(
                viewer.tool_style(tool.action(), cx).0,
                "#ef4444",
                "{tool:?}"
            );
        }
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn presets_and_figure_styles_survive_a_reload_independently(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::Settings;
    let (dir, view, cx) = editable_tab("keep-styles", cx);
    open_annotations_panel(&view, cx);
    cx.update(|_, cx| {
        cx.set_global(Settings::load(Some(&dir)));
        view.update(cx, |viewer, cx| {
            viewer.arm(Tool::Draw, cx);
            viewer.pick_color("#ef4444", cx);
        });
    });
    cx.run_until_parked();
    style_button(&view, cx, "style-marker");
    view.update(cx, |v, cx| {
        v.arm(Tool::Shape(Figure::Rectangle), cx);
        v.pick_color("#3b82f6", cx);
    });
    cx.run_until_parked();
    style_button(&view, cx, "style-fill-custom");
    cx.simulate_input("#22c55e");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    for id in ["style-width-more", "style-opacity-less"] {
        style_button(&view, cx, id);
    }
    clean(&view, cx);
    let settings = Settings::load(Some(&dir));
    let styles = &settings.active.annotation_styles;
    assert_eq!(styles.ink_color.as_deref(), Some("#3b82f6"));
    assert_eq!((styles.ink_thickness, styles.ink_opacity), (6., 0.42));
    assert_eq!(styles.shape_color.as_deref(), Some("#3b82f6"));
    assert_eq!(styles.shape_fill_color.as_deref(), Some("#22c55e"));
    assert_eq!(
        (styles.shape_stroke_width, styles.shape_opacity),
        (2.5, 0.99)
    );
    assert_eq!(styles.highlight_color, None);
    style_button(&view, cx, "style-fill-none");
    assert_eq!(
        Settings::load(Some(&dir))
            .active
            .annotation_styles
            .shape_fill_color,
        None
    );
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_three_draw_presets_set_the_next_stroke_width_and_opacity(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::{PreferenceEdit, Settings};
    let (dir, view, cx) = editable_tab("draw-presets", cx);
    open_annotations_panel(&view, cx);
    cx.update(|_, cx| {
        Settings::set_preference(PreferenceEdit::AnnotationKeepActive(true), cx);
        view.update(cx, |viewer, cx| viewer.arm(Tool::Draw, cx));
    });
    cx.run_until_parked();
    for (id, width, opacity) in [
        ("style-pen", 2., 0.95),
        ("style-pencil", 1., 0.55),
        ("style-marker", 6., 0.42),
    ] {
        style_button(&view, cx, id);
        clean(&view, cx);
        let p = at(&view, cx, 0.2, 0.2);
        let q = p + point(px(80.), px(12.));
        cx.simulate_mouse_down(p, Left, Modifiers::none());
        cx.simulate_mouse_move(q, Left, Modifiers::none());
        cx.simulate_mouse_up(q, Left, Modifiers::none());
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let ink = edits.live().next().unwrap();
            assert_eq!(ink.fields["strokeWidth"], width, "{id}");
            assert_eq!(ink.fields["opacity"], opacity, "{id}");
            assert!(edits.undo() && !edits.dirty());
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();
    }
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn zoomed_ink_keeps_visible_small_pointer_movements(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("zoomed-ink-detail", cx);
    view.update(cx, |viewer, cx| {
        viewer.zoom_to(crate::viewport::Zoom::Manual(8.), viewer.centre());
        viewer.arm(Tool::Draw, cx);
        cx.notify();
    });
    cx.run_until_parked();
    // Use the middle of the measured canvas (not a marker fraction that may
    // be outside the clipped page when zoomed). The page must cover the point.
    let p = cx.read(|cx| {
        let viewer = view.read(cx);
        let p = point(
            px(viewer.origin.0 + viewer.viewport.0 as f32 * 0.5),
            px(viewer.origin.1 + viewer.viewport.1 as f32 * 0.5),
        );
        let doc = viewer.document.as_ref().unwrap();
        let placement = doc.text.placement(1).unwrap();
        assert!(placement.bounds.contains(&p));
        assert!(f32::from(placement.bounds.size.width) > 1600.);
        p
    });
    let offsets = [(0., 0.), (1.5, 0.), (1.5, 1.5), (3., 1.5), (3., 3.)];
    let pos = |(x, y)| p + point(px(x), px(y));
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    for delta in offsets.into_iter().skip(1) {
        cx.simulate_mouse_move(pos(delta), Left, Modifiers::none());
    }
    cx.simulate_mouse_up(pos(offsets[4]), Left, Modifiers::none());
    cx.run_until_parked();
    cx.read(|cx| {
        let (_, edits) = view.read(cx).edit_snapshot().unwrap();
        let ink = edits.live().next().unwrap();
        let path = ink.fields["strokes"][0].as_array().unwrap();
        assert_eq!(
            path.len(),
            offsets.len(),
            "visible zigzag was reduced: {path:?}"
        );
        // The sampled right-angle turns must survive the normal document commit.
        assert!(path[1]["x"].as_f64().unwrap() > path[0]["x"].as_f64().unwrap());
        assert!(path[2]["y"].as_f64().unwrap() > path[1]["y"].as_f64().unwrap());
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_tap_or_a_tiny_stroke_draws_a_dot_without_a_notice(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::{PreferenceEdit, Settings};
    let (dir, view, cx) = editable_tab("ink-dot", cx);
    cx.update(|_, cx| {
        Settings::set_preference(PreferenceEdit::AnnotationKeepActive(true), cx);
        view.update(cx, |viewer, cx| viewer.arm(Tool::Draw, cx));
    });
    cx.run_until_parked();
    for (drawn, (x, moved)) in [(0.2, 0.), (0.4, 0.4), (0.9999, 0.)]
        .into_iter()
        .enumerate()
    {
        let p = at(&view, cx, x, 0.2);
        cx.simulate_mouse_down(p, Left, Modifiers::none());
        if moved > 0. {
            cx.simulate_mouse_move(p + point(px(moved), px(0.)), Left, Modifiers::none());
        }
        cx.simulate_mouse_up(p + point(px(moved), px(0.)), Left, Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
            assert_eq!(edits.live().count(), drawn + 1, "the tap at {x} is kept");
            let ink = edits.live().last().unwrap();
            let path = ink.fields["strokes"][0].as_array().unwrap();
            assert_eq!(path.len(), 2, "{path:?}");
            assert_ne!(path[0], path[1], "a dot has a length to paint");
            assert!(
                path.iter()
                    .all(|p| (0. ..=1.).contains(&p["x"].as_f64().unwrap()))
            );
        });
    }
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn escape_peels_the_stroke_then_the_tool_and_keeps_styles(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("ink-escape", cx);
    view.update(cx, |viewer, cx| {
        viewer.arm(Tool::Draw, cx);
        viewer.pick_color("#ff0000", cx);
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
        assert_eq!(
            view.read(cx).tool_style(Tool::Draw.action(), cx).0,
            "#ff0000"
        );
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
fn blur_cancels_a_held_page_reorder(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("reorder-blur", cx);
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |viewer, cx| viewer.toggle_sidebar(window, cx));
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let label = |cx: &mut VisualTestContext, id| cx.debug_bounds(id).expect(id).center();
    let first = label(cx, "thumb-label-1");
    let second = label(cx, "thumb-label-2") + point(px(0.), px(20.));
    cx.simulate_mouse_down(first, Left, Modifiers::none());
    cx.simulate_mouse_move(second, Left, Modifiers::none());
    cx.read(|cx| assert!(view.read(cx).rail.dropping_slot().is_some()));
    cx.deactivate_window();
    cx.read(|cx| assert_eq!(view.read(cx).rail.dropping_slot(), None));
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

/// A mouse holds the figure or the text box while the other hand pinches on a trackpad.
#[gpui::test]
fn a_pinch_zooms_while_a_figure_or_a_text_box_is_drawn(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("sketch-pinch", cx);
    for tool in [Tool::Shape(Figure::Rectangle), Tool::Text] {
        view.update_in(cx, |viewer, _, cx| viewer.arm(tool, cx));
        cx.run_until_parked();
        let p = at(&view, cx, 0.15, 0.12);
        let q = at(&view, cx, 0.3, 0.2);
        cx.simulate_mouse_down(p, Left, Modifiers::none());
        cx.simulate_mouse_move(q, Left, Modifiers::none());
        assert!(cx.read(|cx| view.read(cx).editor.drawing()), "{tool:?}");
        cx.simulate_event(gpui::PinchEvent {
            position: q,
            delta: 0.25,
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_ne!(at(&view, cx, 0.15, 0.12), p, "{tool:?}");
        cx.simulate_keystrokes("escape");
        cx.simulate_mouse_up(q, Left, Modifiers::none());
        cx.run_until_parked();
    }
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn releasing_after_scroll_uses_the_new_page_placement(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("sketch-release", cx);
    view.update(cx, |viewer, cx| {
        viewer.arm(Tool::Shape(Figure::Rectangle), cx)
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

#[gpui::test]
fn annotation_parity_whiteboard_draws_on_the_first_drag_and_keeps_tools(
    cx: &mut gpui::TestAppContext,
) {
    use crate::shell::{catalog::Command, commands::Action};
    let (dir, view, cx) = editable_tab("board-first-drag", cx);
    let board = crate::whiteboard::create_whiteboard_file(&dir).unwrap();
    view.update(cx, |v, cx| {
        v.shared()
            .unwrap()
            .clone()
            .update(cx, |shared, _| shared.set_test_destination(board.clone()));
        v.document.as_mut().unwrap().grant =
            crate::application::grant::Grant::acquire(board).unwrap();
        v.hand = true;
        v.attach(None, cx);
        cx.notify();
    });
    cx.run_until_parked();
    let start = at(&view, cx, 0.3, 0.2);
    let end = at(&view, cx, 0.5, 0.4);
    cx.simulate_mouse_down(start, Left, Modifiers::none());
    cx.simulate_mouse_move(end, Left, Modifiers::none());
    cx.simulate_mouse_up(end, Left, Modifiers::none());
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            assert_eq!(v.edit_snapshot().unwrap().1.live().count(), 1);
            assert_eq!(v.editor.tool, Some(Tool::Draw));
            v.platform(Action::Reader(Command::QuickNote), window, cx);
        })
    });
    cx.run_until_parked();
    cx.simulate_click(at(&view, cx, 0.3, 0.2), Modifiers::none());
    cx.simulate_keystrokes("escape");
    cx.read(|cx| assert_eq!(view.read(cx).editor.tool, Some(Tool::Note)));
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn unselected_unfilled_shapes_and_diagonal_lines_hit_and_hover_only_on_stroke_while_filled_keep_area(
    cx: &mut gpui::TestAppContext,
) {
    use crate::history::annotations::Kind;
    use gpui::CursorStyle;
    let (dir, view, cx) = editable_tab("shape-hollow-hit", cx);
    let (hollow_rect, hollow_circle, diag_line, filled_rect, filled_circle) =
        view.update(cx, |v, cx| {
            v.hand = false;
            v.editor.tool = None;
            let (_, mut edits) = v.edit_snapshot().unwrap();
            let hr = edits
                .create(
                    Kind::Shape,
                    0,
                    json!({
                        "tool": "rectangle",
                        "rect": {"left": 0.1, "top": 0.08, "width": 0.22, "height": 0.14},
                        "strokeColor": "#ef4444", "strokeWidth": 2.0, "fill": null, "opacity": 1.0
                    }),
                )
                .unwrap();
            let hc = edits
                .create(
                    Kind::Shape,
                    0,
                    json!({
                        "tool": "circle",
                        "rect": {"left": 0.4, "top": 0.08, "width": 0.22, "height": 0.14},
                        "strokeColor": "#2563eb", "strokeWidth": 2.0, "fill": null, "opacity": 1.0
                    }),
                )
                .unwrap();
            let dl = edits
                .create(
                    Kind::Shape,
                    0,
                    json!({
                        "tool": "line",
                        "rect": {"left": 0.68, "top": 0.08, "width": 0.22, "height": 0.14},
                        "points": [{"x": 0.68, "y": 0.08}, {"x": 0.9, "y": 0.22}],
                        "strokeColor": "#16a34a", "strokeWidth": 2.0, "fill": null, "opacity": 1.0
                    }),
                )
                .unwrap();
            let fr = edits
            .create(
                Kind::Shape,
                0,
                json!({
                    "tool": "rectangle",
                    "rect": {"left": 0.1, "top": 0.28, "width": 0.22, "height": 0.14},
                    "strokeColor": "#ef4444", "strokeWidth": 2.0, "fill": "#fde047", "opacity": 1.0
                }),
            )
            .unwrap();
            let fc = edits
            .create(
                Kind::Shape,
                0,
                json!({
                    "tool": "circle",
                    "rect": {"left": 0.4, "top": 0.28, "width": 0.22, "height": 0.14},
                    "strokeColor": "#2563eb", "strokeWidth": 2.0, "fill": "#93c5fd", "opacity": 1.0
                }),
            )
            .unwrap();
            v.commit_edits(edits, cx);
            v.editor.select(None);
            (hr, hc, dl, fr, fc)
        });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // 1. Unselected hollow rectangle: empty interior misses hit/hover and does not drag shape.
    let hr_center = at(&view, cx, 0.21, 0.15);
    let hr_edge = at(&view, cx, 0.1, 0.15);
    let hr_before = cx.read(|cx| {
        view.read(cx)
            .document
            .as_ref()
            .unwrap()
            .edits
            .as_ref()
            .unwrap()
            .get(&hollow_rect)
            .unwrap()
            .fields["rect"]
            .clone()
    });
    cx.read(|cx| {
        let v = view.read(cx);
        assert_ne!(
            v.page_cursor_at(hr_center, cx),
            CursorStyle::PointingHand,
            "hover inside unselected unfilled rectangle must not show shape pointer"
        );
        assert!(
            v.point_hit(hr_center).and_then(|h| h.annotation).is_none(),
            "hit inside unselected unfilled rectangle must pass through"
        );
        assert_eq!(
            v.page_cursor_at(hr_edge, cx),
            CursorStyle::PointingHand,
            "hover on unfilled rectangle stroke must show shape pointer"
        );
    });
    cx.simulate_mouse_down(hr_center, Left, Modifiers::none());
    cx.simulate_mouse_move(hr_center + point(px(30.), px(10.)), Left, Modifiers::none());
    cx.simulate_mouse_up(hr_center + point(px(30.), px(10.)), Left, Modifiers::none());
    cx.run_until_parked();
    cx.read(|cx| {
        let v = view.read(cx);
        assert!(
            v.editor.selected.is_empty(),
            "dragging inside unselected unfilled rectangle must not select it"
        );
        let after = &v
            .document
            .as_ref()
            .unwrap()
            .edits
            .as_ref()
            .unwrap()
            .get(&hollow_rect)
            .unwrap()
            .fields["rect"];
        assert_eq!(after, &hr_before, "dragging inside must not move rectangle");
    });

    // Clicking the stroke selects the rectangle; once selected, its interior hovers & drags.
    cx.simulate_click(hr_edge, Modifiers::none());
    cx.run_until_parked();
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.editor.selected, vec![hollow_rect.clone()]);
        assert_eq!(
            v.page_cursor_at(hr_center, cx),
            CursorStyle::OpenHand,
            "a selected rectangle can be carried by its interior"
        );
    });
    cx.simulate_mouse_down(hr_center, Left, Modifiers::none());
    cx.simulate_mouse_move(hr_center + point(px(24.), px(0.)), Left, Modifiers::none());
    cx.simulate_mouse_up(hr_center + point(px(24.), px(0.)), Left, Modifiers::none());
    cx.run_until_parked();
    cx.read(|cx| {
        let after = &view
            .read(cx)
            .document
            .as_ref()
            .unwrap()
            .edits
            .as_ref()
            .unwrap()
            .get(&hollow_rect)
            .unwrap()
            .fields["rect"];
        assert_ne!(after, &hr_before, "selected rectangle drags from interior");
    });

    // Clear selection for remaining unselected checks.
    cx.update(|_, cx| view.update(cx, |v, _| v.editor.select(None)));

    // 2. Unselected unfilled circle: interior passes through, stroke hits & hovers.
    let hc_center = at(&view, cx, 0.51, 0.15);
    let hc_edge = at(&view, cx, 0.51, 0.08);
    cx.read(|cx| {
        let v = view.read(cx);
        assert_ne!(v.page_cursor_at(hc_center, cx), CursorStyle::PointingHand);
        assert_eq!(v.page_cursor_at(hc_edge, cx), CursorStyle::PointingHand);
    });
    cx.simulate_click(hc_center, Modifiers::none());
    cx.read(|cx| assert!(view.read(cx).editor.selected.is_empty()));
    cx.simulate_click(hc_edge, Modifiers::none());
    cx.read(|cx| assert_eq!(view.read(cx).editor.selected, vec![hollow_circle.clone()]));
    cx.update(|_, cx| view.update(cx, |v, _| v.editor.select(None)));

    // 3. Diagonal line: off-line corner misses both unselected AND selected; line midpoint hits.
    let dl_off = at(&view, cx, 0.68, 0.22);
    let dl_mid = at(&view, cx, 0.79, 0.15);
    cx.read(|cx| {
        let v = view.read(cx);
        assert_ne!(v.page_cursor_at(dl_off, cx), CursorStyle::PointingHand);
        assert_eq!(v.page_cursor_at(dl_mid, cx), CursorStyle::PointingHand);
    });
    cx.simulate_click(dl_off, Modifiers::none());
    cx.read(|cx| assert!(view.read(cx).editor.selected.is_empty()));
    cx.simulate_click(dl_mid, Modifiers::none());
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.editor.selected, vec![diag_line.clone()]);
        assert_ne!(
            v.page_cursor_at(dl_off, cx),
            CursorStyle::PointingHand,
            "off-line corner of diagonal line stays pass-through even when selected"
        );
    });
    cx.update(|_, cx| view.update(cx, |v, _| v.editor.select(None)));

    // 4. Filled rectangle & filled circle: whole interior hits & hovers while unselected.
    let fr_center = at(&view, cx, 0.21, 0.35);
    let fc_center = at(&view, cx, 0.51, 0.35);
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.page_cursor_at(fr_center, cx), CursorStyle::PointingHand);
        assert_eq!(v.page_cursor_at(fc_center, cx), CursorStyle::PointingHand);
    });
    cx.simulate_click(fr_center, Modifiers::none());
    cx.read(|cx| assert_eq!(view.read(cx).editor.selected, vec![filled_rect.clone()]));
    cx.simulate_click(fc_center, Modifiers::none());
    cx.read(|cx| assert_eq!(view.read(cx).editor.selected, vec![filled_circle.clone()]));

    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn pen_and_shape_tools_share_one_line_colour_while_other_tools_and_existing_marks_stay_separate(
    cx: &mut gpui::TestAppContext,
) {
    use crate::shell::settings::Settings;
    let (dir, view, cx) = editable_tab("one-line-colour", cx);
    cx.update(|_, cx| cx.set_global(Settings::load(Some(&dir))));
    open_annotations_panel(&view, cx);
    let square_pt = saved_square(&view, cx);

    // Give highlight its own yellow colour before touching the line colour.
    view.update(cx, |viewer, cx| {
        viewer.arm(Tool::Highlight, cx);
        viewer.pick_color("#ffd400", cx);
        viewer.arm(Tool::Draw, cx);
    });
    cx.run_until_parked();

    // Pick green on the pen (and switch pen type): rectangle and arrow draw green too.
    style_button(&view, cx, "style-marker");
    view.update(cx, |viewer, cx| {
        assert!(viewer.pick_color("#22c55e", cx));
    });
    cx.run_until_parked();

    let p = at(&view, cx, 0.45, 0.15);
    let q = p + point(px(70.), px(20.));
    cx.simulate_mouse_down(p, Left, Modifiers::none());
    cx.simulate_mouse_move(q, Left, Modifiers::none());
    cx.simulate_mouse_up(q, Left, Modifiers::none());
    cx.run_until_parked();

    for (figure, y_frac) in [(Figure::Rectangle, 0.30), (Figure::Arrow, 0.48)] {
        view.update(cx, |viewer, cx| {
            viewer.arm(Tool::Shape(figure), cx);
            assert_eq!(viewer.current_color(cx), Some("#22c55e"), "{figure:?}");
        });
        cx.run_until_parked();
        let start = at(&view, cx, 0.45, y_frac);
        let end = start + point(px(80.), px(35.));
        cx.simulate_mouse_down(start, Left, Modifiers::none());
        cx.simulate_mouse_move(end, Left, Modifiers::none());
        cx.simulate_mouse_up(end, Left, Modifiers::none());
        cx.run_until_parked();
    }

    cx.read(|cx| {
        let viewer = view.read(cx);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        let draw = edits
            .live()
            .find(|e| e.fields["tool"] == "draw")
            .expect("drawn ink stroke");
        let rect = edits
            .live()
            .find(|e| e.identity.id != ID && e.fields["tool"] == "rectangle")
            .expect("drawn rectangle");
        let arrow = edits
            .live()
            .find(|e| e.fields["tool"] == "arrow")
            .expect("drawn arrow");
        assert_eq!(draw.fields["strokeColor"], "#22c55e");
        assert_eq!(rect.fields["strokeColor"], "#22c55e");
        assert_eq!(arrow.fields["strokeColor"], "#22c55e");
        // Every shape type shares the green colour; markup, text and note keep their own.
        assert_eq!(
            viewer
                .tool_style(Tool::Shape(Figure::Circle).action(), cx)
                .0,
            "#22c55e"
        );
        assert_eq!(
            viewer.tool_style(Tool::Shape(Figure::Line).action(), cx).0,
            "#22c55e"
        );
        assert_eq!(viewer.tool_style(Tool::Highlight.action(), cx).0, "#ffd400");
        assert_ne!(viewer.tool_style(Tool::Underline.action(), cx).0, "#22c55e");
        assert_ne!(viewer.tool_style(Tool::StrikeOut.action(), cx).0, "#22c55e");
        assert_ne!(viewer.tool_style(Tool::Squiggly.action(), cx).0, "#22c55e");
        assert_ne!(viewer.tool_style(Tool::Text.action(), cx).0, "#22c55e");
        assert_ne!(viewer.tool_style(Tool::Note.action(), cx).0, "#22c55e");
    });

    // Picking yellow on highlight must not turn rectangle or pen yellow.
    view.update(cx, |viewer, cx| {
        viewer.arm(Tool::Highlight, cx);
        viewer.pick_color("#f59e0b", cx);
    });
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.tool_style(Tool::Highlight.action(), cx).0, "#f59e0b");
        assert_eq!(viewer.tool_style(Tool::Draw.action(), cx).0, "#22c55e");
        assert_eq!(
            viewer
                .tool_style(Tool::Shape(Figure::Rectangle).action(), cx)
                .0,
            "#22c55e"
        );
    });

    // Choosing a custom colour on ellipse sets the colour for pen and every shape too,
    // while keeping thickness, opacity and fill per tool.
    view.update(cx, |viewer, cx| {
        viewer.arm(Tool::Shape(Figure::Circle), cx);
    });
    cx.run_until_parked();
    style_button(&view, cx, "style-color-custom");
    cx.simulate_input("#06b6d4");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        let styles = &cx.global::<Settings>().active.annotation_styles;
        assert_eq!(viewer.tool_style(Tool::Draw.action(), cx).0, "#06b6d4");
        assert_eq!(
            viewer
                .tool_style(Tool::Shape(Figure::Rectangle).action(), cx)
                .0,
            "#06b6d4"
        );
        assert_eq!((styles.ink_thickness, styles.ink_opacity), (6., 0.42));
        assert_eq!((styles.shape_stroke_width, styles.shape_opacity), (2., 1.));
        assert_eq!(styles.shape_fill_color, None);
    });

    // Recolouring an existing annotation changes only that one, leaving the tool colour untouched.
    cx.update(|_, cx| {
        view.update(cx, |viewer, _| viewer.editor.disarm());
    });
    cx.simulate_click(square_pt, Modifiers::none());
    cx.run_until_parked();
    view.update(cx, |viewer, cx| {
        assert_eq!(viewer.editor.selected, vec![ID.to_owned()]);
        assert!(viewer.pick_color("#8b5cf6", cx));
    });
    cx.read(|cx| {
        let viewer = view.read(cx);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        assert_eq!(edits.get(ID).unwrap().fields["strokeColor"], "#8b5cf6");
        assert_eq!(viewer.tool_style(Tool::Draw.action(), cx).0, "#06b6d4");
        assert_eq!(
            viewer
                .tool_style(Tool::Shape(Figure::Rectangle).action(), cx)
                .0,
            "#06b6d4"
        );
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn shared_line_colour_updates_second_window_and_survives_restart(cx: &mut gpui::TestAppContext) {
    use crate::{
        application::grant::Grant,
        pilot_edit::PilotEdit,
        shell::settings::Settings,
        viewport::tab::tests::{install, test_tab},
        workspace::document::SharedDocument,
    };
    use gpui::AppContext;
    let dir = crate::store::testing::scratch("one-line-colour-two-windows");
    let path = dir.join("sample.pdf");
    fs::write(&path, b"%PDF-1.4\n").unwrap();
    let grant = Grant::acquire(path.clone()).unwrap();
    install(cx, Some(dir.clone()), None);
    cx.update(|cx| cx.set_global(Settings::load(Some(&dir))));
    cx.update(crate::field::install);

    let open_window = |tab_id: &'static str, cx: &mut gpui::TestAppContext| {
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], "rev-1").unwrap();
        let handle = cx.add_window(|window, cx| {
            let shared =
                cx.new(|cx| SharedDocument::new(path.clone(), "rev-1".into(), Some(edits), cx));
            let viewer = cx.new(|cx| test_tab(tab_id, shared, &grant, window, cx));
            crate::viewport::chrome::ChromeViewerHost::new(viewer, window, cx)
        });
        let view = cx.read(|cx| handle.read(cx).unwrap().viewer());
        (handle, view)
    };

    let (h1, win1) = open_window("win-1", cx);
    let (h2, win2) = open_window("win-2", cx);
    let mut cx1 = VisualTestContext::from_window(h1.into(), cx);
    let mut cx2 = VisualTestContext::from_window(h2.into(), cx);
    cx1.refresh().unwrap();
    cx2.refresh().unwrap();
    cx1.run_until_parked();
    cx2.run_until_parked();

    // Arm pen in window 1 and rectangle in window 2; choose green in window 1.
    win1.update(&mut cx1, |viewer, cx| {
        viewer.arm(Tool::Draw, cx);
        assert!(viewer.pick_color("#22c55e", cx));
    });
    cx1.run_until_parked();
    win2.update(&mut cx2, |viewer, cx| {
        viewer.arm(Tool::Shape(Figure::Rectangle), cx);
        assert_eq!(viewer.current_color(cx), Some("#22c55e"));
    });
    cx2.run_until_parked();

    let start = at(&win2, &cx2, 0.25, 0.25);
    let end = start + point(px(90.), px(40.));
    cx2.simulate_mouse_down(start, Left, Modifiers::none());
    cx2.simulate_mouse_move(end, Left, Modifiers::none());
    cx2.simulate_mouse_up(end, Left, Modifiers::none());
    cx2.run_until_parked();
    cx2.read(|cx| {
        let (_, edits) = win2.read(cx).edit_snapshot().unwrap();
        let rect = edits.live().next().expect("rectangle drawn in window 2");
        assert_eq!(rect.fields["strokeColor"], "#22c55e");
    });

    // Restart: reload settings from disk and verify both keys were written together.
    let raw: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(raw["annotationStyles"]["inkColor"], "#22c55e");
    assert_eq!(raw["annotationStyles"]["shapeColor"], "#22c55e");

    cx1.update(|_, cx| cx.set_global(Settings::load(Some(&dir))));
    cx1.read(|cx| {
        let viewer = win1.read(cx);
        assert_eq!(viewer.tool_style(Tool::Draw.action(), cx).0, "#22c55e");
        assert_eq!(
            viewer.tool_style(Tool::Shape(Figure::Arrow).action(), cx).0,
            "#22c55e"
        );
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn old_settings_with_distinct_ink_and_shape_colours_open_without_jump_then_join_on_first_pick(
    cx: &mut gpui::TestAppContext,
) {
    use crate::shell::settings::Settings;
    let (dir, view, cx) = editable_tab("old-line-colours", cx);
    fs::write(
        dir.join("settings.json"),
        br##"{"annotationStyles":{"inkColor":"#ef4444","shapeColor":"#3b82f6"}}"##,
    )
    .unwrap();
    cx.update(|_, cx| cx.set_global(Settings::load(Some(&dir))));
    cx.run_until_parked();

    // Opening an old settings file keeps both distinct values without a jump.
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.tool_style(Tool::Draw.action(), cx).0, "#ef4444");
        assert_eq!(
            viewer
                .tool_style(Tool::Shape(Figure::Rectangle).action(), cx)
                .0,
            "#3b82f6"
        );
    });

    // First new colour choice joins them together and persists both keys.
    view.update(cx, |viewer, cx| {
        viewer.arm(Tool::Draw, cx);
        assert!(viewer.pick_color("#22c55e", cx));
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert_eq!(viewer.tool_style(Tool::Draw.action(), cx).0, "#22c55e");
        assert_eq!(
            viewer
                .tool_style(Tool::Shape(Figure::Rectangle).action(), cx)
                .0,
            "#22c55e"
        );
    });
    let reloaded = Settings::load(Some(&dir));
    assert_eq!(
        reloaded.active.annotation_styles.ink_color.as_deref(),
        Some("#22c55e")
    );
    assert_eq!(
        reloaded.active.annotation_styles.shape_color.as_deref(),
        Some("#22c55e")
    );
    let _ = fs::remove_dir_all(dir);
}

fn keep_active_menu_state(view: &Entity<Viewer>, cx: &mut VisualTestContext) -> (bool, bool) {
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer
                .annotations_more_entries(cx)
                .into_iter()
                .find_map(|entry| match entry {
                    crate::ui::MenuEntry::Item(item)
                        if item.value
                            == crate::viewport::controls::Choice::ToggleKeepToolActive =>
                    {
                        Some((item.checked == Some(true), item.disabled))
                    }
                    _ => None,
                })
                .expect("Keep selected tool active menu item")
        })
    })
}

#[gpui::test]
fn pen_follows_keep_tool_active_off_selects_stroke_and_undoes_cleanly(
    cx: &mut gpui::TestAppContext,
) {
    let (dir, view, cx) = editable_tab("pen-keep-active-off", cx);
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.arm(Tool::Draw, cx)));
    cx.run_until_parked();
    assert_eq!(
        keep_active_menu_state(&view, cx),
        (false, false),
        "box is off and enabled for the pen by default"
    );

    let start = at(&view, cx, 0.2, 0.2);
    let end = start + point(px(90.), px(25.));
    cx.simulate_mouse_down(start, Left, Modifiers::none());
    cx.simulate_mouse_move(end, Left, Modifiers::none());
    cx.simulate_mouse_up(end, Left, Modifiers::none());
    cx.run_until_parked();

    cx.read(|cx| {
        let viewer = view.read(cx);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        let stroke = edits.live().next().expect("one stroke drawn");
        assert_eq!(edits.live().count(), 1);
        assert_eq!(
            viewer.editor.tool, None,
            "pen returns to the pointer when Keep tool on is off"
        );
        assert!(!viewer.hand);
        assert_eq!(
            viewer.editor.selected,
            vec![stroke.identity.id.clone()],
            "the drawn stroke is selected, matching a rectangle"
        );
    });

    // Undo removes the single stroke and clears its selection.
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.history(false, cx)));
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = view.read(cx);
        let (_, edits) = viewer.edit_snapshot().unwrap();
        assert_eq!(edits.live().count(), 0);
        assert!(!edits.dirty());
        assert_eq!(viewer.editor.tool, None);
        assert!(viewer.editor.selected.is_empty());
    });
    let _ = fs::remove_dir_all(dir);
}

#[gpui::test]
fn pen_stays_active_when_keep_tool_active_is_on_and_in_whiteboard_and_tablet_mode(
    cx: &mut gpui::TestAppContext,
) {
    use evb_pointer::{PointerSample, Source};

    let draw_two = |view: &Entity<Viewer>, cx: &mut VisualTestContext, source: Option<Source>| {
        for y in [0.2, 0.35] {
            let p = at(view, cx, 0.2, y);
            let q = p + point(px(80.), px(15.));
            let mut step = || {
                cx.simulate_mouse_down(p, Left, Modifiers::none());
                cx.simulate_mouse_move(q, Left, Modifiers::none());
                cx.simulate_mouse_up(q, Left, Modifiers::none());
            };
            if let Some(src) = source {
                PointerSample::new(src).dispatch(step);
            } else {
                step();
            }
            cx.run_until_parked();
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert_eq!(viewer.editor.tool, Some(Tool::Draw));
                assert!(viewer.editor.selected.is_empty());
            });
        }
    };

    // 1. Box on: pen stays active across strokes.
    {
        let (dir, view, wcx) = editable_tab("pen-keep-active-on", cx);
        view.update(wcx, |viewer, cx| {
            assert!(viewer.set_keep_tool_active(true, cx));
            viewer.arm(Tool::Draw, cx);
        });
        wcx.run_until_parked();
        assert_eq!(keep_active_menu_state(&view, wcx), (true, false));
        draw_two(&view, wcx, None);
        wcx.read(|cx| assert_eq!(view.read(cx).edit_snapshot().unwrap().1.live().count(), 2));
        let _ = fs::remove_dir_all(dir);
    }

    // 2. Whiteboard: box is ticked and disabled, pen stays active across strokes.
    {
        let (dir, view, wcx) = editable_tab("pen-keep-active-whiteboard", cx);
        let board = crate::whiteboard::create_whiteboard_file(&dir).unwrap();
        view.update(wcx, |v, cx| {
            v.shared()
                .unwrap()
                .clone()
                .update(cx, |shared, _| shared.set_test_destination(board.clone()));
            v.document.as_mut().unwrap().grant =
                crate::application::grant::Grant::acquire(board).unwrap();
            v.attach(None, cx);
            cx.notify();
        });
        wcx.run_until_parked();
        assert_eq!(keep_active_menu_state(&view, wcx), (true, true));
        draw_two(&view, wcx, None);
        wcx.read(|cx| assert_eq!(view.read(cx).edit_snapshot().unwrap().1.live().count(), 2));
        let _ = fs::remove_dir_all(dir);
    }

    // 3. Pen tablet mode: box is ticked and disabled, pen stays active across strokes.
    {
        let (dir, view, wcx) = editable_tab("pen-keep-active-tablet", cx);
        tablet_mode(&view, wcx, Tool::Draw);
        assert_eq!(keep_active_menu_state(&view, wcx), (true, true));
        draw_two(&view, wcx, Some(Source::Pen));
        wcx.read(|cx| assert_eq!(view.read(cx).edit_snapshot().unwrap().1.live().count(), 2));
        let _ = fs::remove_dir_all(dir);
    }
}
