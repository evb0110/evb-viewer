//! A change made by a focus listener is on screen at once.
//!
//! GPUI runs focus listeners at the end of a draw, where it drops a view's request for another
//! frame. Without a repair the change waits for the next mouse move or caret blink.
use super::{first_frame::Rig, *};
use gpui::TestAppContext;
use serde_json::Value;

/// What the last frame shows: its painted boxes and its accessibility nodes.
fn shown(window: &Window) -> Vec<String> {
    let tree = window.debug_a11y_tree_json().unwrap();
    let tree: Value = serde_json::from_str(&tree).unwrap();
    let nodes = tree["nodes"].as_object().unwrap();
    let focus = format!("focus {}", tree["gpui_focus"]);
    window
        .painted_quads()
        .iter()
        .map(|quad| format!("{quad:?}"))
        .chain(nodes.iter().map(|(id, node)| format!("{id} {node}")))
        .chain([focus])
        .collect()
}

/// What a redraw changes in a window that has nothing left to draw.
fn late(rig: &mut Rig) -> Option<String> {
    rig.view.run_until_parked();
    let (is, due) = rig.view.update(|window, cx| {
        let is = shown(window);
        window.refresh();
        window.draw(cx).clear(cx);
        (is, shown(window))
    });
    if is == due {
        return None;
    }
    let only = |a: &[String], b: &[String]| {
        let line = a.iter().find(|line| !b.contains(line));
        line.map_or(String::new(), |line| line.chars().take(400).collect())
    };
    Some(format!(
        "shows {:?}, due {:?}",
        only(&is, &due),
        only(&due, &is)
    ))
}

fn check(rig: &mut Rig, wrong: &mut Vec<String>, name: &str, change: impl FnOnce(&mut Rig)) {
    rig.settle();
    assert_eq!(late(rig), None, "before {name}");
    change(rig);
    wrong.extend(late(rig).map(|late| format!("{name}: {late}")));
}

fn focus_reader(rig: &mut Rig) {
    rig.with(|w, window, cx| w.focus_active(window, cx));
}

fn with_viewer(rig: &mut Rig, change: impl FnOnce(&mut Viewer, &mut Window, &mut Context<Viewer>)) {
    rig.with(|w, window, cx| {
        let viewer = w.active_viewer().unwrap().clone();
        viewer.update(cx, |viewer, cx| change(viewer, window, cx));
    });
}

#[gpui::test]
fn what_a_focus_listener_changes_is_drawn_at_once(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut rig = Rig::new(crate::store::testing::scratch("focus-redraw"), cx);
    rig.view.simulate_accessibility_activation();
    rig.view.update(|window, _| window.activate_window());
    // The first key hides hover, which redraws the window by itself.
    rig.view.simulate_keystrokes("f24");
    focus_reader(&mut rig);
    let mut wrong = Vec::new();

    // `on_blur`: the page box closes.
    rig.viewer_action(Action::Reader(Command::PageNavigation));
    check(&mut rig, &mut wrong, "on_blur", focus_reader);
    rig.viewer_action(Action::Reader(Command::PageNavigation));
    check(&mut rig, &mut wrong, "on_blur, window left", |rig| {
        rig.view.deactivate_window()
    });
    rig.view.update(|window, _| window.activate_window());

    // `on_focus_out`: the zoom panel closes.
    with_viewer(&mut rig, |viewer, window, cx| {
        viewer.open_zoom_popover(window, cx)
    });
    check(&mut rig, &mut wrong, "on_focus_out", focus_reader);

    // `on_focus`: the page range chooses its own row.
    rig.viewer_action(Action::Reader(Command::Print));
    check(&mut rig, &mut wrong, "on_focus", |rig| {
        with_viewer(rig, |viewer, window, cx| {
            let range = viewer.output_range_focus(cx);
            window.focus(&range, cx);
        })
    });
    rig.view.simulate_keystrokes("escape");

    // `on_focus_in`: the pane that gets the keyboard is the one in front.
    rig.run(Action::SplitRight);
    check(&mut rig, &mut wrong, "on_focus_in", |rig| {
        rig.with(|w, window, cx| {
            let front = w.model.active_tab().cloned();
            let other = w.model.panes.iter().filter_map(|pane| pane.active.clone());
            let other = other
                .into_iter()
                .find(|tab| Some(tab) != front.as_ref())
                .unwrap();
            let focus = w.tabs[&other].read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        })
    });

    // `on_focus_lost`: the focused control is gone, so the reader has the keyboard.
    check(&mut rig, &mut wrong, "on_focus_lost", |rig| {
        rig.with(|_, window, cx| window.focus(&cx.focus_handle(), cx))
    });

    rig.finish();
    assert!(wrong.is_empty(), "drawn late:\n{}", wrong.join("\n"));
}

/// The title row could show a DjVu twice; its tab's menu and the View menu did nothing.
#[gpui::test]
fn a_djvu_splits_from_the_menus_too(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut rig = Rig::new(crate::store::testing::scratch("djvu-split"), cx);
    let djvu = rig.djvu.clone();
    rig.with(|w, window, cx| w.activate(&djvu, window, cx));
    rig.run(Action::SplitRight);
    rig.with(|w, _, cx| {
        let shown: Vec<_> = w
            .model
            .panes
            .iter()
            .filter_map(|p| p.active.clone())
            .collect();
        assert_eq!(shown.len(), 2);
        let document = |tab: &String| w.tabs[tab].read(cx).shared().map(|d| d.entity_id());
        assert!(document(&shown[0]).is_some());
        assert_eq!(document(&shown[0]), document(&shown[1]));
    });
    rig.finish();
}
