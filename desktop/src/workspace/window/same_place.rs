//! Splitting, joining and moving a divider keep what each view shows.
use super::*;
use crate::{layout::PageBox, viewport::Zoom, workspace::session::Session};
use gpui::{TestAppContext, VisualTestContext};

const PAGE: PageBox = PageBox {
    view_box: [0., 0., 595., 842.],
    rotation: 0,
    user_unit: 1.,
};

/// What a view shows: its zoom, the page at its top edge, the share of that page above the edge
/// (zero in a gap), the space above the page in a gap, that gap, the height of the page area,
/// and how far the view can still scroll down.
#[derive(Clone, Copy, Debug)]
struct Seen {
    zoom: f64,
    page: usize,
    down: f64,
    above: f64,
    gap: f64,
    height: f64,
    below: f64,
}

impl Seen {
    #[track_caller]
    fn same_place(&self, other: &Self, what: &str) {
        let resting_at_top = (other.above - other.gap.min(20.0)).abs() <= 1.0
            && (self.above - self.gap.min(20.0)).abs() <= 1.0;
        assert!(
            self.page == other.page
                && (self.down - other.down).abs() < 0.002
                // A gap is thinner at a smaller zoom, and a top-of-page rest keeps its natural inset.
                && (resting_at_top || (self.above - other.above.min(self.gap)).abs() <= 1.0),
            "{what}: {self:?} is not the place of {other:?}"
        );
    }
}

struct Rig {
    handle: WorkspaceHandle,
    view: VisualTestContext,
    root: PathBuf,
}

impl Rig {
    fn new(name: &str, pages: Vec<PageBox>, cx: &mut TestAppContext) -> Self {
        crate::viewport::NO_LOADING_INDICATORS.set(true);
        let root = crate::store::testing::scratch(name);
        cx.update(|cx| {
            let options = session::tests::test_session(cx);
            let path = root.join("book.pdf");
            std::fs::write(&path, b"%PDF-1.4\n").unwrap();
            let readers = &cx.global::<Session>().readers;
            let opened = readers.inert_pdf_pages(path, pages);
            open(options, vec![Seed::opened(Ok(opened))], None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| session::workspaces(cx)[0]);
        let view = VisualTestContext::from_window(handle.window(), cx);
        view.simulate_resize(size(px(1440.), px(900.)));
        let mut rig = Self { handle, view, root };
        rig.draw();
        rig
    }

    /// One frame: what it shows must be right at once.
    fn draw(&mut self) {
        self.view.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    fn with<R>(
        &mut self,
        f: impl FnOnce(&mut WorkspaceWindow, &mut Window, &mut Context<WorkspaceWindow>) -> R,
    ) -> R {
        self.handle.update(&mut self.view, f).unwrap()
    }

    fn front(&mut self) -> String {
        self.with(|w, _, _| w.model.active_pane.clone())
    }

    fn split(&mut self, pane: &str, direction: Direction) -> String {
        let new = self
            .with(|w, window, cx| w.split_pane(pane, direction, true, window, cx))
            .unwrap();
        self.draw();
        new
    }

    fn join(&mut self, pane: &str) {
        self.with(|w, window, cx| {
            for other in w.model.layout.panes().into_iter().filter(|id| id != pane) {
                w.close_side(&other, window, cx);
            }
        });
        self.draw();
        self.with(|w, _, _| assert_eq!(w.model.panes.len(), 1));
    }

    fn viewer(&mut self, pane: &str) -> Entity<Viewer> {
        self.with(|w, _, _| w.tabs[w.model.pane(pane).unwrap().active.as_ref().unwrap()].clone())
    }

    /// The share of page 2 left of the middle of the view.
    fn middle(&mut self, pane: &str) -> f64 {
        let viewer = self.viewer(pane);
        self.view
            .read(|cx| viewer.read(cx).middle_across_for_test(2))
    }

    fn seen(&mut self, pane: &str) -> Seen {
        let viewer = self.viewer(pane);
        let ([zoom, down, above, gap, height, below], page) =
            self.view.read(|cx| viewer.read(cx).place_for_test());
        Seen {
            zoom,
            page,
            down,
            above,
            gap,
            height,
            below,
        }
    }
}

/// Opens the book in each mode, zoom and place, and hands the only pane to `check`.
fn everywhere(
    name: &str,
    cx: &mut TestAppContext,
    check: impl Fn(&mut Rig, &str, &str, Option<f64>),
) {
    let mut rig = Rig::new(name, vec![PAGE; 9], cx);
    let pane = rig.front();
    let viewer = rig.viewer(&pane);
    for continuous in [true, false] {
        for (zoom, typed) in [
            (Zoom::FitHeight, None),
            (Zoom::FitWidth, None),
            (Zoom::Manual(0.7), Some(0.7)),
            (Zoom::Manual(1.6), Some(1.6)),
        ] {
            for (page, offset) in [(1, 0.0), (4, 0.0), (4, 170.0), (2, -7.0)] {
                // Page by page this turns back to the end of page 1, which a smaller zoom cannot
                // put at the top edge.
                if offset < 0.0 && !continuous {
                    continue;
                }
                viewer.update(&mut rig.view, |viewer, cx| {
                    viewer.show_place_for_test(continuous, zoom, page, offset, cx)
                });
                rig.draw();
                let what = format!("{zoom:?}, continuous {continuous}, page {page} at {offset}");
                check(&mut rig, &pane, &what, typed);
                rig.with(|w, _, _| assert_eq!(w.model.panes.len(), 1));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&rig.root);
}

#[gpui::test]
fn a_split_shows_the_same_place_twice_and_joining_brings_it_back(cx: &mut TestAppContext) {
    use Direction::{Down, Right};
    everywhere("split-place", cx, |rig, first, what, typed| {
        let start = rig.seen(first);
        for directions in [&[Down][..], &[Right], &[Down, Right], &[Right, Down]] {
            for &direction in directions {
                let source = rig.viewer(first);
                let source_zoom = rig
                    .view
                    .read(|cx| source.read(cx).view_zoom_and_sidebar_for_test().0);
                let anchor = rig.view.read(|cx| source.read(cx).split_anchor_for_test());
                let before = rig.seen(first);
                let new = rig.split(first, direction);
                let (old, new_seen) = (rig.seen(first), rig.seen(&new));
                let new_view = rig.viewer(&new);
                let new_zoom_mode = rig
                    .view
                    .read(|cx| new_view.read(cx).view_zoom_and_sidebar_for_test().0);
                let what = format!("{what}, {directions:?}");
                old.same_place(&before, &format!("{what}: the old view"));
                assert_eq!(
                    new_zoom_mode, source_zoom,
                    "{what}: the new side keeps the source pane's zoom mode"
                );
                rig.view
                    .read(|cx| new_view.read(cx).assert_split_landing(anchor));
                assert!(
                    (old.height - new_seen.height).abs() <= 1.0,
                    "{what}: {old:?} {new_seen:?}"
                );
                if let Some(typed) = typed {
                    assert_eq!(old.zoom, typed, "{what}");
                }
            }
            rig.join(first);
            let back = rig.seen(first);
            back.same_place(&start, &format!("{what}, {directions:?}: joined"));
            assert!((back.zoom - start.zoom).abs() < 1e-6);
        }
    });
}

#[gpui::test]
fn closing_a_pane_and_moving_a_divider_keep_the_place(cx: &mut TestAppContext) {
    use Direction::{Down, Right};
    everywhere("divider-place", cx, |rig, first, what, _| {
        let start = rig.seen(first);
        for direction in [Down, Right] {
            let new = rig.split(first, direction);
            // The bounds of joined splits stay known: take the split that is in the layout.
            let id = rig.with(|w, _, _| {
                let mut ids = w.split_ids_for_test();
                ids.retain(|id| w.split_ratio_for_test(id).is_some());
                assert_eq!(ids.len(), 1);
                ids.remove(0)
            });
            for ratio in [0.7, 0.4, 0.5] {
                rig.with(|w, _, cx| {
                    w.set_split_ratio_for_test(&id, ratio);
                    cx.notify();
                });
                rig.draw();
                let seen = [first, &new].map(|pane| rig.seen(pane));
                if direction == Down {
                    let even = (seen[0].height - seen[1].height).abs() <= 1.0;
                    assert_eq!(even, ratio == 0.5, "the divider moved");
                }
                for now in seen {
                    // The end of the pages may not reach the top edge of a taller view.
                    if now.below > 0.5 || now.down > start.down {
                        now.same_place(&start, &format!("{what}, {direction:?} at {ratio}"));
                    }
                }
            }
            rig.with(|w, window, cx| {
                let tab = w.model.pane(&new).unwrap().active.clone().unwrap();
                w.close_tab(&tab, window, cx);
            });
            rig.draw();
            rig.seen(first)
                .same_place(&start, &format!("{what}: closed"));
        }
    });
}

/// A sliver of a narrow page at the top edge does not pull a wide page back to the middle.
#[gpui::test]
fn a_narrow_page_at_the_top_edge_leaves_the_place_across(cx: &mut TestAppContext) {
    use Direction::{Down, Right};
    const WIDE: PageBox = PageBox {
        view_box: [0., 0., 2384., 1684.],
        ..PAGE
    };
    let mut rig = Rig::new("narrow-top", vec![PAGE, WIDE, PAGE], cx);
    let first = rig.front();
    let viewer = rig.viewer(&first);
    viewer.update(&mut rig.view, |viewer, cx| {
        viewer.show_place_for_test(true, Zoom::Manual(1.5), 2, -30.0, cx)
    });
    rig.draw();
    rig.view.simulate_event(gpui::ScrollEvent {
        position: gpui::point(px(700.), px(500.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(-900.), px(0.))),
        ..Default::default()
    });
    rig.draw();
    let start = rig.middle(&first);
    assert!(start > 0.7, "{start}");
    for direction in [Right, Down] {
        let new = rig.split(&first, direction);
        let new_view = rig.viewer(&new);
        assert_eq!(
            rig.view
                .read(|cx| new_view.read(cx).view_zoom_and_sidebar_for_test().0),
            Zoom::Manual(1.5),
            "{direction:?}: new split side keeps source zoom"
        );
        for pane in [&first, &new] {
            let now = rig.middle(pane);
            assert!((now - start).abs() < 0.001, "{direction:?}: {now} {start}");
        }
        rig.join(&first);
        let now = rig.middle(&first);
        assert!((now - start).abs() < 0.001, "joined: {now} {start}");
    }
    rig.view.simulate_resize(size(px(1100.), px(700.)));
    rig.draw();
    let now = rig.middle(&first);
    assert!((now - start).abs() < 0.001, "resized: {now} {start}");
    let _ = std::fs::remove_dir_all(&rig.root);
}

/// One flick moved the pages, then the page list under the pointer, then the pages again.
#[gpui::test]
fn a_scroll_keeps_to_what_it_began_on_until_a_press_or_a_key(cx: &mut TestAppContext) {
    use gpui::ScrollSource::{Pointer, Touch};
    use gpui::TouchPhase::{self, Ended, Moved, Started};
    let mut rig = Rig::new("scroll-owner", vec![PAGE; 60], cx);
    let pane = rig.front();
    let viewer = rig.viewer(&pane);
    viewer.update(&mut rig.view, |viewer, cx| {
        viewer.show_place_for_test(true, Zoom::Manual(1.), 20, 0., cx)
    });
    rig.draw();
    let open = |rig: &Rig| {
        rig.view
            .read(|cx| viewer.read(cx).view_zoom_and_sidebar_for_test().1)
    };
    assert!(!open(&rig));
    let button = rig
        .view
        .read(|cx| viewer.read(cx).button_bounds_for_test("toggle-sidebar"))
        .unwrap()
        .center();
    let (pages, list) = (
        gpui::point(px(900.), px(500.)),
        gpui::point(px(100.), px(500.)),
    );
    // What is left of the book below the view, and how far the page list has scrolled.
    let places = |rig: &mut Rig| {
        let below = rig.seen(&pane).below;
        (
            below,
            rig.view.read(|cx| viewer.read(cx).rail_scroll_for_test()),
        )
    };
    let packet = |rig: &mut Rig, at, phase: TouchPhase, dy: f32, source| {
        rig.view
            .simulate_mouse_move(at, None, gpui::Modifiers::default());
        rig.view.simulate_event(gpui::ScrollEvent {
            position: at,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(dy))),
            touch_phase: phase,
            source,
            ..Default::default()
        });
        assert_eq!(rig.view.update(|window, _| window.mouse_position()), at);
        rig.draw();
        places(rig)
    };
    let send = |rig: &mut Rig, at, phase, dy| packet(rig, at, phase, dy, Pointer);
    let coast = |rig: &mut Rig, at| packet(rig, at, Moved, -60., Touch);

    let before = places(&mut rig).0;
    let begun = send(&mut rig, pages, Started, -60.).0;
    assert!(begun < before);
    assert!(
        send(&mut rig, button, Moved, -60.).0 < begun,
        "over the toolbar the pages go on"
    );
    rig.view.simulate_click(button, gpui::Modifiers::default());
    rig.draw();
    let first = places(&mut rig).1;
    assert!(first > 0., "the list opens at the page, not at its top");
    for _ in 0..4 {
        rig.view
            .executor()
            .advance_clock(std::time::Duration::from_millis(300));
        rig.draw();
    }
    assert!(open(&rig));
    let rest = places(&mut rig);
    for at in [list, pages] {
        assert_eq!(coast(&mut rig, at), rest, "after the click");
    }

    let listed = send(&mut rig, list, Started, -60.);
    assert!(
        listed.0 == rest.0 && listed.1 > rest.1,
        "{rest:?} {listed:?}"
    );
    let on = send(&mut rig, pages, Moved, -60.);
    assert!(on.0 == rest.0 && on.1 > listed.1, "{listed:?} {on:?}");
    for shift in [true, false] {
        rig.view.simulate_modifiers_change(gpui::Modifiers {
            shift,
            ..Default::default()
        });
    }
    let on = send(&mut rig, pages, Moved, -10.);
    assert!(on.1 > listed.1 + 60., "a modifier alone ends nothing");
    rig.view.simulate_keystrokes("f7");
    if !cfg!(windows) {
        let more = send(&mut rig, list, Moved, -10.);
        assert!(more.0 == on.0 && more.1 > on.1, "the finger scrolls on");
        rig.view.simulate_keystrokes("f7");
    }
    let on = places(&mut rig);
    assert_eq!(coast(&mut rig, list), on, "after a key");
    send(&mut rig, list, Ended, 0.);

    // A wheel without phases: a pause begins the next scroll.
    let turned = send(&mut rig, pages, Moved, -60.);
    assert!(turned.0 < on.0);
    rig.view.simulate_click(pages, gpui::Modifiers::default());
    let rest = places(&mut rig);
    assert_eq!(send(&mut rig, pages, Moved, -60.), rest, "it spins on");
    rig.view
        .executor()
        .advance_clock(std::time::Duration::from_millis(250));
    assert!(send(&mut rig, pages, Moved, -60.).0 < rest.0);

    // The window no longer reaches the place where the scroll began.
    send(&mut rig, gpui::point(px(100.), px(820.)), Started, -10.);
    rig.view.simulate_resize(size(px(1440.), px(600.)));
    rig.draw();
    let rest = places(&mut rig);
    assert_eq!(send(&mut rig, list, Moved, -60.), rest);
    let _ = std::fs::remove_dir_all(&rig.root);
}
