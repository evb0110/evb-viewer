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
/// (zero in a gap), the space above the page in a gap, that gap, and the height of the page area.
#[derive(Clone, Copy, Debug)]
struct Seen {
    zoom: f64,
    page: usize,
    down: f64,
    above: f64,
    gap: f64,
    height: f64,
}

impl Seen {
    #[track_caller]
    fn same_place(&self, other: &Self, what: &str) {
        assert!(
            self.page == other.page
                && (self.down - other.down).abs() < 0.002
                // A gap is thinner at a smaller zoom, and the page before never shows.
                && (self.above - other.above.min(self.gap)).abs() <= 1.0,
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
    fn new(name: &str, cx: &mut TestAppContext) -> Self {
        crate::viewport::NO_LOADING_INDICATORS.set(true);
        let root = crate::store::testing::scratch(name);
        cx.update(|cx| {
            let options = session::tests::test_session(cx);
            let path = root.join("book.pdf");
            std::fs::write(&path, b"%PDF-1.4\n").unwrap();
            let readers = &cx.global::<Session>().readers;
            let opened = readers.inert_pdf_pages(path, vec![PAGE; 9]);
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
        self.with(|w, window, cx| w.join_panes(pane, window, cx));
        self.draw();
        self.with(|w, _, _| assert_eq!(w.model.panes.len(), 1));
    }

    fn viewer(&mut self, pane: &str) -> Entity<Viewer> {
        self.with(|w, _, _| w.tabs[w.model.pane(pane).unwrap().active.as_ref().unwrap()].clone())
    }

    fn seen(&mut self, pane: &str) -> Seen {
        let viewer = self.viewer(pane);
        let ([zoom, down, above, gap, height], page) =
            self.view.read(|cx| viewer.read(cx).place_for_test());
        Seen {
            zoom,
            page,
            down,
            above,
            gap,
            height,
        }
    }
}

/// Opens the book in each mode, zoom and place, and hands the only pane to `check`.
fn everywhere(
    name: &str,
    cx: &mut TestAppContext,
    check: impl Fn(&mut Rig, &str, &str, Option<f64>),
) {
    let mut rig = Rig::new(name, cx);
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
                rig.view.update(|_, cx| {
                    viewer.update(cx, |viewer, cx| {
                        viewer.show_place_for_test(continuous, zoom, page, offset, cx)
                    })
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
                let before = rig.seen(first);
                let new = rig.split(first, direction);
                let (old, new) = (rig.seen(first), rig.seen(&new));
                let what = format!("{what}, {directions:?}");
                old.same_place(&before, &format!("{what}: the old view"));
                new.same_place(&old, &format!("{what}: the new view"));
                assert!(
                    (old.height - new.height).abs() <= 1.0,
                    "{what}: {old:?} {new:?}"
                );
                assert!(
                    (old.zoom - new.zoom).abs() < 0.002,
                    "{what}: {old:?} {new:?}"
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
            let id = rig.with(|w, _, _| w.split_ids_for_test()[0].clone());
            for ratio in [0.7, 0.4, 0.5] {
                rig.with(|w, _, cx| {
                    w.set_split_ratio_for_test(&id, ratio);
                    cx.notify();
                });
                rig.draw();
                for pane in [first, &new] {
                    let what = format!("{what}, {direction:?} at {ratio}");
                    rig.seen(pane).same_place(&start, &what);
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
