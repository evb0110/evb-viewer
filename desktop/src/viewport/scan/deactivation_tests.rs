//! A drag whose release went to another window must not finish on a later click.
use super::{preview::image_of, *};
use gpui::{Modifiers, MouseButton, VisualTestContext, point, size};

const COMMITTED: Rect = Rect {
    rotation_degrees: 0,
    x_normalized: 0.3,
    y_normalized: 0.3,
    width_normalized: 0.4,
    height_normalized: 0.4,
};

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn leave_and_return(cx: &mut VisualTestContext) {
    cx.deactivate_window();
    cx.update(|window, _| {
        assert!(!window.is_window_active());
        window.activate_window();
    });
    draw(cx);
}

#[gpui::test]
fn a_drag_left_by_the_window_keeps_the_committed_choice(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-drag-left", cx);
    cx.simulate_resize(size(px(1280.), px(800.)));
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |viewer, cx| {
            viewer.toggle_scan(window, cx);
            // The original shows its boxes in this mode.
            viewer.scan_edit(
                |o| {
                    o.preserve_original_quality = true;
                    o.edit_page(1, |p| {
                        p.manual_content_boxes.set(Half::Full, Some(COMMITTED));
                    });
                },
                cx,
            );
            let whole = Area {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            };
            let image = image_of(image::RgbaImage::new(400, 600), 0);
            let generation = viewer.shared().unwrap().read(cx).generation;
            viewer.scan.set_shown_rendered(Arc::new(Rendered {
                source: None,
                key: Key {
                    edits: 0,
                    page: 1,
                    settings: String::new(),
                    records: 0,
                    generation,
                },
                original: image.clone(),
                turned: (400, 600),
                rotation: 0,
                outputs: vec![Shown {
                    half: Half::Full,
                    image,
                    canvas_size: (400.0, 600.0),
                    mode: OutputMode::Color,
                    region: whole,
                    content: None,
                    canvas_content: whole,
                    fold_clip: (0.0, 0.0),
                    margin_geometry: None,
                }],
                detected: true,
                layout_known: true,
                layout: Default::default(),
            }));
        });
    });
    draw(cx);

    let choice = |cx: &mut VisualTestContext| {
        view.read_with(cx, |viewer, cx| {
            let page = viewer.scan_options(cx).page(1);
            page.manual_content_boxes.get(Half::Full).copied()
        })
    };
    let page = view.read_with(cx, |viewer, _| viewer.scan.image.expect("a drawn original"));
    let at = |x: f32, y: f32| page.origin + point(page.size.width * x, page.size.height * y);
    let (grip, away, blank) = (at(0.3, 0.5), at(0.45, 0.5), at(0.1, 0.1));
    let grab = |cx: &mut VisualTestContext| {
        cx.simulate_mouse_down(grip, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(away, MouseButton::Left, Modifiers::none());
        view.read_with(cx, |viewer, _| {
            let drag = viewer.scan.drag.as_ref().expect("the grip is held");
            assert_ne!(drag.now, drag.from);
        });
    };

    grab(cx);
    leave_and_return(cx);
    cx.simulate_click(blank, Modifiers::none());
    assert_eq!(choice(cx), Some(COMMITTED));

    // The same drag released in the window still commits.
    grab(cx);
    cx.simulate_mouse_up(away, MouseButton::Left, Modifiers::none());
    assert_ne!(choice(cx), Some(COMMITTED));

    // The other things held on the previews end with it.
    cx.update(|_, cx| {
        view.update(cx, |viewer, _| {
            viewer.scan.cutter_drag = Some(CutterDrag {
                source: None,
                original: true,
                split: None,
                span: f32::from(page.size.width),
                start_x: 0.5,
                now_x: 0.6,
                start_px: 0.0,
                moved: true,
                rotation: 0,
            });
            viewer.scan.zone_drag = Some(ZoneDrag {
                kind: ZoneKind::Fill,
                mode: ZoneDragMode::Draw,
                start: (0.1, 0.1),
                now: (0.4, 0.4),
                rotation: 0,
            });
            viewer.scan.placement_drag = Some(PlacementDrag {
                half: Half::Full,
                bounds: page,
                start: grip,
                from: None,
                hover: Alignment::BottomRight,
                moved: true,
            });
            viewer.scan.rail.thumb_drag = Some(1.0);
        })
    });
    leave_and_return(cx);
    cx.simulate_click(blank, Modifiers::none());
    view.read_with(cx, |viewer, cx| {
        assert!(viewer.scan.cutter_drag.is_none());
        assert!(viewer.scan.zone_drag.is_none());
        assert!(viewer.scan.placement_drag.is_none());
        assert!(viewer.scan.rail.thumb_drag.is_none());
        let page = viewer.scan_options(cx).page(1);
        assert_eq!(page.manual_split, None);
        assert!(page.manual_zones.fill.is_empty());
        assert_eq!(page.placement_overrides.get(Half::Full), None);
    });
    let _ = std::fs::remove_dir_all(dir);
}
