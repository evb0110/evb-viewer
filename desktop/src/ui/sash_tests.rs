//! `ui::Sash` on the real edges of this app.
use super::sash::{PaintedSash, Sash, SashPanel, painted_sash};
use gpui::{
    Axis, ElementId, Modifiers, MouseButton, MouseDownEvent, Point, SharedString, TestAppContext,
    point, px, size,
};

/// Table-driven proof over ALL 7 real panel edges in the real `WorkspaceWindow`:
/// Sidebar, Text Review, Scan Cleanup (Page List & Settings), Assistant, Split Horizontal,
/// and Split Vertical. Every edge paints the identical 1 px rest / 3 px hover-drag-focus line
/// and behaves identically for drag, limit-and-back, release outside, Escape, double click,
/// arrows / Shift+arrows, and Home/End.
#[gpui::test]
fn all_real_edges_share_one_look_and_behaviour(cx: &mut TestAppContext) {
    use crate::shell::settings::{
        ASSISTANT_WIDTH_DEFAULT, ASSISTANT_WIDTH_MAX, ASSISTANT_WIDTH_MIN, PreferenceEdit,
        SIDEBAR_WIDTH_DEFAULT, SIDEBAR_WIDTH_MAX, SIDEBAR_WIDTH_MIN, Settings,
    };
    use crate::workspace::layout::{Direction, Node};

    #[derive(Clone, Copy)]
    enum EdgeKind {
        Sidebar,
        TextReview,
        ScanPageList,
        ScanSettings,
        Assistant,
        SplitHorizontal,
        SplitVertical,
    }

    let cases = [
        (
            "sidebar",
            EdgeKind::Sidebar,
            Axis::Horizontal,
            SashPanel::Before,
        ),
        (
            "text-review",
            EdgeKind::TextReview,
            Axis::Horizontal,
            SashPanel::After,
        ),
        (
            "scan-page-list",
            EdgeKind::ScanPageList,
            Axis::Horizontal,
            SashPanel::Before,
        ),
        (
            "scan-settings",
            EdgeKind::ScanSettings,
            Axis::Horizontal,
            SashPanel::After,
        ),
        (
            "assistant",
            EdgeKind::Assistant,
            Axis::Horizontal,
            SashPanel::After,
        ),
        (
            "split-horizontal",
            EdgeKind::SplitHorizontal,
            Axis::Horizontal,
            SashPanel::Before,
        ),
        (
            "split-vertical",
            EdgeKind::SplitVertical,
            Axis::Vertical,
            SashPanel::Before,
        ),
    ];

    for (name, kind, axis, panel) in cases {
        let root = crate::store::testing::scratch(&format!("one-sash-{name}"));
        let (handle, _) = crate::workspace::session::tests::three_tabs(&root, cx);
        let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
        view.simulate_resize(size(px(1400.0), px(900.0)));
        view.run_until_parked();

        // Mount the real view for this edge and collect its sash id, limits, default and size reader.
        let (sash_id, min_size, max_size, default_size, split_id) = match kind {
            EdgeKind::Sidebar => {
                let id = handle
                    .update(&mut view, |w, window, cx| {
                        let viewer = w.active_viewer().unwrap().clone();
                        viewer.update(cx, |v, cx| {
                            v.toggle_sidebar(window, cx);
                            v.sidebar_sash_id()
                        })
                    })
                    .unwrap();
                (
                    id,
                    SIDEBAR_WIDTH_MIN as f32,
                    (SIDEBAR_WIDTH_MAX as f32).min(1400.0 - 320.0 - Sash::GAP),
                    SIDEBAR_WIDTH_DEFAULT as f32,
                    None,
                )
            }
            EdgeKind::TextReview => {
                let (id, min_w, max_w, default_w) = handle
                    .update(&mut view, |w, window, cx| {
                        let viewer = w.active_viewer().unwrap().clone();
                        viewer.update(cx, |v, cx| {
                            v.toggle_review(window, cx);
                            let id = v.review_sash_id();
                            let def = v.review_effective_width(cx);
                            let (min_w, max_w) = v.review_width_limits();
                            (id, min_w, max_w, def)
                        })
                    })
                    .unwrap();
                (id, min_w, max_w, default_w, None)
            }
            EdgeKind::ScanPageList => {
                let (id, max_w) = handle
                    .update(&mut view, |w, window, cx| {
                        let viewer = w.active_viewer().unwrap().clone();
                        viewer.update(cx, |v, cx| {
                            v.open_multi_page_scan_for_test(window, cx);
                            (v.scan_page_list_sash_id(), v.scan_panel_limits().0)
                        })
                    })
                    .unwrap();
                (id, 128.0, max_w, 224.0, None)
            }
            EdgeKind::ScanSettings => {
                let (id, max_w) = handle
                    .update(&mut view, |w, window, cx| {
                        let viewer = w.active_viewer().unwrap().clone();
                        viewer.update(cx, |v, cx| {
                            v.toggle_scan(window, cx);
                            (v.scan_settings_sash_id(), v.scan_panel_limits().1)
                        })
                    })
                    .unwrap();
                view.run_until_parked();
                let advanced = view.debug_bounds("scan-advanced").unwrap();
                view.simulate_click(advanced.center(), Modifiers::none());
                (id, 240.0, max_w, 320.0, None)
            }
            EdgeKind::Assistant => {
                let id = handle
                    .update(&mut view, |w, window, cx| {
                        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
                        crate::assistant::runtime::install_with(
                            Some(root.join("assistant")),
                            true,
                            Vec::new(),
                            cx,
                        );
                        let viewer = w.active_viewer().unwrap().clone();
                        let tab = w.agent_tabs().0.cloned().unwrap();
                        crate::assistant::panel::toggle(Some(tab), Some(viewer), window, cx);
                        crate::assistant::panel::sash_id(window)
                    })
                    .unwrap();
                (
                    id,
                    ASSISTANT_WIDTH_MIN as f32,
                    (ASSISTANT_WIDTH_MAX as f32).min(1400.0 - 320.0 - Sash::GAP),
                    ASSISTANT_WIDTH_DEFAULT as f32,
                    None,
                )
            }
            EdgeKind::SplitHorizontal | EdgeKind::SplitVertical => {
                let dir = if matches!(kind, EdgeKind::SplitHorizontal) {
                    Direction::Right
                } else {
                    Direction::Down
                };
                let pane_id = handle
                    .update(&mut view, |w, _, _| w.agent_tabs().1[0].1.clone())
                    .unwrap();
                handle
                    .update(&mut view, |w, window, cx| {
                        w.open_split_menu(&pane_id, window, cx);
                        w.choose_split_for_test(dir, window, cx);
                    })
                    .unwrap();
                view.run_until_parked();
                let _ = view.update(|window, cx| window.draw(cx));
                let (split, available) = handle
                    .update(&mut view, |w, _, _| {
                        let split = w.split_ids_for_test().into_iter().next().unwrap();
                        let available = w.split_available_for_test(&split).unwrap();
                        (split, available)
                    })
                    .unwrap();
                let (min_r, max_r) = Node::split_ratio_bounds(f64::from(available));
                (
                    ElementId::Name(SharedString::from(format!("divider-{split}"))),
                    (min_r * f64::from(available)) as f32,
                    (max_r * f64::from(available)) as f32,
                    0.5 * available,
                    Some(split),
                )
            }
        };

        let read_size = |view: &mut gpui::VisualTestContext| -> f32 {
            handle
                .update(view, |w, window, cx| match kind {
                    EdgeKind::Sidebar => {
                        f32::from(window.viewport_size().width)
                            - f32::from(w.active_viewer().unwrap().read(cx).pane().width)
                            - Sash::GAP
                    }
                    EdgeKind::TextReview => w
                        .active_viewer()
                        .unwrap()
                        .read(cx)
                        .review_effective_width(cx),
                    EdgeKind::ScanPageList => {
                        w.active_viewer()
                            .unwrap()
                            .read(cx)
                            .scan_effective_panel_widths()
                            .0
                    }
                    EdgeKind::ScanSettings => {
                        w.active_viewer()
                            .unwrap()
                            .read(cx)
                            .scan_effective_panel_widths()
                            .1
                    }
                    EdgeKind::Assistant => {
                        let persisted = cx.global::<Settings>().active.assistant_width as f32;
                        Sash::live_size(sash_id.clone(), cx).unwrap_or(persisted)
                    }
                    EdgeKind::SplitHorizontal | EdgeKind::SplitVertical => {
                        let sid = split_id.as_ref().unwrap();
                        let ratio = w.split_ratio_for_test(sid).unwrap();
                        let available = w.split_available_for_test(sid).unwrap();
                        (ratio * f64::from(available)) as f32
                    }
                })
                .unwrap()
        };

        let draw = |view: &mut gpui::VisualTestContext| {
            view.run_until_parked();
            view.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        };
        let painted = |view: &mut gpui::VisualTestContext| -> PaintedSash {
            view.read(|cx| {
                painted_sash(sash_id.clone(), cx)
                    .unwrap_or_else(|| panic!("{name}: sash {sash_id:?} was not painted"))
            })
        };
        let line_thickness = |p: &PaintedSash| -> f32 {
            match axis {
                Axis::Horizontal => f32::from(p.line.size.width),
                Axis::Vertical => f32::from(p.line.size.height),
            }
        };
        let line_start = |p: &PaintedSash| -> f32 {
            match axis {
                Axis::Horizontal => f32::from(p.line.origin.x),
                Axis::Vertical => f32::from(p.line.origin.y),
            }
        };
        let offset_pt = |base: Point<gpui::Pixels>, delta: f32| match axis {
            Axis::Horizontal => point(base.x + px(delta), base.y),
            Axis::Vertical => point(base.x, base.y + px(delta)),
        };
        let grow_sign = match panel {
            SashPanel::Before => 1.0_f32,
            SashPanel::After => -1.0_f32,
        };

        let none = Modifiers::none();
        let left = Some(MouseButton::Left);

        // Ensure pointer is away from the sash for Rest check.
        view.simulate_mouse_move(point(px(2.0), px(2.0)), None, none);
        draw(&mut view);
        let (border, primary) = view.read(Sash::line_colors);

        // 1. Rest: 1 px hairline in theme.border.
        let rest = painted(&mut view);
        assert!(!rest.lit, "{name}: rest must not be lit");
        assert_eq!(rest.color, border, "{name}: rest color");
        assert_eq!(line_thickness(&rest), 1.0, "{name}: rest thickness");

        // 2. Hover: 3 px primary line centered on the rest hairline.
        let center = rest.line.center();
        view.simulate_mouse_move(center, None, none);
        draw(&mut view);
        let hovered = painted(&mut view);
        assert!(hovered.lit, "{name}: hover must be lit");
        assert_eq!(hovered.color, primary, "{name}: hover color");
        assert_eq!(line_thickness(&hovered), 3.0, "{name}: hover thickness");
        assert!(
            (line_start(&hovered) - (line_start(&rest) - 1.0)).abs() < 0.01,
            "{name}: hover line must be centered on rest hairline"
        );

        // 3. Drag + limit and back + Escape restore.
        let start_size = read_size(&mut view);
        view.simulate_mouse_down(center, MouseButton::Left, none);
        draw(&mut view);
        assert!(
            view.read(|cx| Sash::is_dragging(sash_id.clone(), cx)),
            "{name}: dragging must be active"
        );
        let dragging_paint = painted(&mut view);
        assert!(dragging_paint.lit, "{name}: dragging must be lit");
        assert_eq!(dragging_paint.color, primary, "{name}: dragging color");
        assert_eq!(
            line_thickness(&dragging_paint),
            3.0,
            "{name}: dragging thickness"
        );

        let overshoot = (max_size - start_size) + 120.0;
        view.simulate_mouse_move(offset_pt(center, grow_sign * overshoot), left, none);
        draw(&mut view);
        assert!(
            (read_size(&mut view) - max_size).abs() <= 1.5,
            "{name}: drag past max should clamp to {max_size}, got {}",
            read_size(&mut view)
        );
        // Move back 60 px while still 60 px past the max edge: stays clamped at max!
        view.simulate_mouse_move(
            offset_pt(center, grow_sign * (overshoot - 60.0)),
            left,
            none,
        );
        draw(&mut view);
        assert!(
            (read_size(&mut view) - max_size).abs() <= 1.5,
            "{name}: pointer still past edge must remain clamped at {max_size}, got {}",
            read_size(&mut view)
        );
        // Move back past the max edge by 40 px: moves again!
        view.simulate_mouse_move(
            offset_pt(center, grow_sign * (max_size - start_size - 40.0)),
            left,
            none,
        );
        draw(&mut view);
        assert!(
            (read_size(&mut view) - (max_size - 40.0)).abs() <= 2.0,
            "{name}: moving back past edge should reach {}, got {}",
            max_size - 40.0,
            read_size(&mut view)
        );

        // Escape restores start size and ends drag.
        view.simulate_keystrokes("escape");
        draw(&mut view);
        assert!(
            !view.read(|cx| Sash::is_dragging(sash_id.clone(), cx)),
            "{name}: Escape must end drag"
        );
        assert!(
            (read_size(&mut view) - start_size).abs() <= 1.5,
            "{name}: Escape must restore {start_size}, got {}",
            read_size(&mut view)
        );

        // 4. Release outside window (mouse move with no button pressed).
        let c2 = painted(&mut view).line.center();
        let step_dir = if start_size + 32.0 <= max_size {
            32.0
        } else {
            -32.0
        };
        view.simulate_mouse_down(c2, MouseButton::Left, none);
        view.simulate_mouse_move(offset_pt(c2, grow_sign * step_dir), left, none);
        view.simulate_mouse_move(point(px(5.0), px(5.0)), None, none);
        draw(&mut view);
        assert!(
            !view.read(|cx| Sash::is_dragging(sash_id.clone(), cx)),
            "{name}: release outside must end drag"
        );
        assert!(
            (read_size(&mut view) - (start_size + step_dir)).abs() <= 2.0,
            "{name}: release outside must keep {}, got {}",
            start_size + step_dir,
            read_size(&mut view)
        );

        // 5. Double click resets to default size.
        let c3 = painted(&mut view).line.center();
        view.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: c3,
            modifiers: none,
            click_count: 2,
            first_mouse: false,
        });
        draw(&mut view);
        assert!(
            !view.read(|cx| Sash::is_dragging(sash_id.clone(), cx)),
            "{name}: double click must not leave drag active"
        );
        assert!(
            (read_size(&mut view) - default_size).abs() <= 2.0,
            "{name}: double click must reset to {default_size}, got {}",
            read_size(&mut view)
        );

        // 6. Keyboard focus lights 3 px primary line; arrows (16), Shift+arrows (32), Home/End.
        let focus = painted(&mut view).focus;
        view.simulate_mouse_move(point(px(2.0), px(2.0)), None, none);
        view.update(|window, cx| {
            window.focus(&focus, cx);
            window.draw(cx).clear(cx);
        });
        let focused = painted(&mut view);
        assert!(focused.lit, "{name}: focus must be lit");
        assert_eq!(focused.color, primary, "{name}: focus color");
        assert_eq!(line_thickness(&focused), 3.0, "{name}: focus thickness");

        let before_keys = read_size(&mut view);
        let (pos_key, shift_neg_key) = match axis {
            Axis::Horizontal => ("right", "shift-left"),
            Axis::Vertical => ("down", "shift-up"),
        };
        view.simulate_keystrokes(pos_key);
        draw(&mut view);
        let expected_after_arrow = (before_keys + grow_sign * 16.0).clamp(min_size, max_size);
        assert!(
            (read_size(&mut view) - expected_after_arrow).abs() <= 2.0,
            "{name}: {pos_key} should move to {expected_after_arrow}, got {}",
            read_size(&mut view)
        );
        let after_arrow = read_size(&mut view);
        view.simulate_keystrokes(shift_neg_key);
        draw(&mut view);
        let expected_after_shift = (after_arrow - grow_sign * 32.0).clamp(min_size, max_size);
        assert!(
            (read_size(&mut view) - expected_after_shift).abs() <= 2.0,
            "{name}: {shift_neg_key} should move to {expected_after_shift}, got {}",
            read_size(&mut view)
        );

        view.simulate_keystrokes("home");
        draw(&mut view);
        assert!(
            (read_size(&mut view) - min_size).abs() <= 2.0,
            "{name}: Home should reach {min_size}, got {}",
            read_size(&mut view)
        );

        view.simulate_keystrokes("end");
        draw(&mut view);
        assert!(
            (read_size(&mut view) - max_size).abs() <= 2.0,
            "{name}: End should reach {max_size}, got {}",
            read_size(&mut view)
        );

        view.update(|window, _| window.remove_window());
        view.run_until_parked();
        let _ = std::fs::remove_dir_all(&root);
    }
}
