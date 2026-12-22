//! No wrong first frame: the first frame drawn after a change already has the layout the window
//! settles in. A frame may show the old state whole, or the new one whole, never a mixture.
//!
//! GPUI's `DebugBelow` outlines every element it paints, so the outlines of a frame are the bounds
//! of all of its controls, rows and panes. Page pictures and thumbnails are painted without
//! elements and may come later.
use super::*;
use crate::{
    layout::PageBox,
    pilot_edit::{NoteDraft, PilotEdit},
    shell::{catalog::language, settings::PreferenceEdit},
    workspace::session::{self, Session},
};
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use std::cell::RefCell;

/// Every element's bounds, sorted.
type Outlines = Vec<[f32; 4]>;

/// What one frame shows: its elements, the zoom and page in the toolbar, and the page area those are
/// for beside the measured one.
#[derive(Clone, Default)]
struct Frame {
    outlines: Outlines,
    place: String,
    areas: [(f64, f64); 2],
}

impl Frame {
    fn new(outlines: Outlines, workspace: &WorkspaceWindow, cx: &App) -> Self {
        let (place, areas) = place(workspace, cx);
        Self {
            outlines,
            place,
            areas,
        }
    }

    /// Whether the toolbar's zoom is for exactly the area the pages got.
    fn fits(&self) -> bool {
        let [shown, measured] = self.areas;
        (shown.0 - measured.0).abs() < 0.01 && (shown.1 - measured.1).abs() < 0.01
    }
}

const PAGE: PageBox = PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};
/// Causes that are not fixed yet: the changes they show in, and the elements they move. One that
/// no longer shows fails the test, so it cannot outlive its fix.
type Unfixed = (&'static str, fn(&str, &[f32; 4]) -> bool);
const UNFIXED: &[Unfixed] = &[
    (
        "the tab strip scrolls to the shown tab a frame late",
        |_, b| b[1] + b[3] <= 41.,
    ),
    ("page list rows come a frame late", |name, _| {
        name.contains("sidebar")
            || [
                "resize with an uneven split",
                "interface size",
                "open scan cleanup",
                "resize with scan cleanup",
            ]
            .contains(&name)
    }),
];

const WIDTHS: [f32; 6] = [480., 700., 900., 1100., 1400., 1920.];

thread_local! {
    static FRAMES: RefCell<Option<Vec<Frame>>> = const { RefCell::new(None) };
}

/// Called as a frame starts: what a frame defers runs before the next frame.
pub(super) fn record(workspace: &Entity<WorkspaceWindow>, window: &mut Window, cx: &mut App) {
    if FRAMES.with_borrow(Option::is_some) {
        let workspace = workspace.clone();
        window.defer(cx, move |window, cx| {
            let frame = Frame::new(outlines(window), workspace.read(cx), cx);
            FRAMES.with_borrow_mut(|frames| frames.iter_mut().for_each(|f| f.push(frame.clone())));
        });
    }
}

fn place(workspace: &WorkspaceWindow, cx: &App) -> (String, [(f64, f64); 2]) {
    let Some(viewer) = workspace.active_viewer() else {
        return Default::default();
    };
    let (place, shown, measured) = viewer.read(cx).drawn_place();
    if place.is_empty() || place.starts_with('–') {
        return (place, Default::default());
    }
    (place, [shown, measured])
}

fn outlines(window: &Window) -> Outlines {
    let scale = window.scale_factor();
    let mut frame: Outlines = window
        .painted_quads()
        .iter()
        .filter(|quad| quad.border_color == gpui::red())
        .map(|quad| {
            let b = quad.bounds;
            [
                b.origin.x.as_f32() / scale,
                b.origin.y.as_f32() / scale,
                b.size.width.as_f32() / scale,
                b.size.height.as_f32() / scale,
            ]
        })
        .collect();
    frame.sort_by(|a, b| a.partial_cmp(b).unwrap());
    frame
}

/// The bounds in `a` that `b` has none for.
fn missing(a: &Frame, b: &Frame) -> Outlines {
    let near = |x: &[f32; 4], y: &[f32; 4]| x.iter().zip(y).all(|(x, y)| (x - y).abs() <= 0.5);
    if a.outlines.len() == b.outlines.len()
        && a.outlines.iter().zip(&b.outlines).all(|(x, y)| near(x, y))
    {
        return Outlines::new();
    }
    let mut rest = b.outlines.clone();
    a.outlines
        .iter()
        .filter(|bounds| {
            let found = rest.iter().position(|other| near(bounds, other));
            found.map(|at| rest.remove(at)).is_none()
        })
        .copied()
        .collect()
}

struct Rig {
    handle: WorkspaceHandle,
    view: VisualTestContext,
    root: PathBuf,
    width: f32,
    wrong: Vec<String>,
    /// How many frames each cause in `UNFIXED` still spoils.
    known: [usize; UNFIXED.len()],
    pdf: String,
    djvu: String,
    scan: String,
}

impl Rig {
    fn new(root: PathBuf, cx: &mut TestAppContext) -> Self {
        cx.update(|cx| {
            let options = session::tests::test_session(cx);
            cx.set_global(gpui::DebugBelow);
            let mut seed = |name: &str, editable: bool| {
                let path = root.join(name);
                std::fs::write(&path, format!("%PDF-1.4\n%{name}\n")).unwrap();
                let readers = &cx.global::<Session>().readers;
                let opened = readers.inert_pdf_pages(path.clone(), vec![PAGE; 3]);
                let revision = crate::engine::file_revision(&path).unwrap();
                let edits = editable.then(|| {
                    let mut edits = PilotEdit::new(path.clone(), None);
                    edits.import(vec![], &revision).unwrap();
                    edits
                });
                let mut seed = Seed::opened(Ok(opened));
                seed.tab.shared = Some(cx.new(|cx| SharedDocument::new(path, revision, edits, cx)));
                seed
            };
            let seeds = vec![
                seed("alpha.pdf", true),
                seed("beta.pdf", false),
                seed("gamma.pdf", false),
            ];
            open(options, seeds, None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| session::workspaces(cx)[0]);
        let mut view = VisualTestContext::from_window(handle.window(), cx);
        view.simulate_resize(size(px(1100.), px(800.)));
        let tabs = handle
            .update(&mut view, |w, window, cx| {
                let tabs = w.model.tabs();
                for tab in &tabs {
                    w.activate(tab, window, cx);
                }
                w.tabs[&tabs[1]].update(cx, |viewer, cx| viewer.become_djvu_for_test(cx));
                w.activate(&tabs[0], window, cx);
                tabs
            })
            .unwrap();
        Self {
            handle,
            view,
            root,
            width: 1100.,
            wrong: Vec::new(),
            known: [0; UNFIXED.len()],
            pdf: tabs[0].clone(),
            djvu: tabs[1].clone(),
            scan: tabs[2].clone(),
        }
    }

    fn settle(&mut self) -> Frame {
        self.view.run_until_parked();
        self.with(|w, _, cx| {
            for viewer in w.tabs.values() {
                viewer.update(cx, |viewer, _| viewer.delay_opening_notice_for_test());
            }
        });
        let mut last = Frame::default();
        for _ in 0..6 {
            let handle = self.handle;
            let frame = self.view.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                outlines(window)
            });
            let frame = self
                .view
                .read(|cx| Frame::new(frame, handle.read(cx).unwrap(), cx));
            self.view.run_until_parked();
            if frame.place == last.place
                && missing(&frame, &last).is_empty()
                && missing(&last, &frame).is_empty()
            {
                return frame;
            }
            last = frame;
        }
        panic!("the window never settles");
    }

    /// Makes one change and compares every frame it draws with the state before and after.
    fn check(&mut self, name: &str, change: impl FnOnce(&mut Self)) {
        let from = self.width;
        let before = self.settle();
        FRAMES.set(Some(Vec::new()));
        change(self);
        self.view.run_until_parked();
        let frames = FRAMES.take().unwrap();
        let after = self.settle();
        let full_screen = self.view.update(|window, _| shell::fullscreen(window));
        for (index, frame) in frames.iter().chain([&after]).enumerate() {
            // A full screen has no toolbar.
            if !full_screen && !frame.fits() {
                self.wrong.push(format!(
                    "{name} at {from} to {}, frame {}: the toolbar is for {:?}, the pages have {:?}",
                    self.width,
                    index + 1,
                    frame.areas[0],
                    frame.areas[1],
                ));
            }
            let mut early = missing(frame, &after);
            let mut late = missing(&after, frame);
            if early.is_empty() && late.is_empty() && frame.place == after.place
                || missing(frame, &before).is_empty()
                    && missing(&before, frame).is_empty()
                    && frame.place == before.place
            {
                continue;
            }
            for (cause, count) in UNFIXED.iter().zip(&mut self.known) {
                let all = early.len() + late.len();
                early.retain(|bounds| !cause.1(name, bounds));
                late.retain(|bounds| !cause.1(name, bounds));
                *count += usize::from(early.len() + late.len() < all);
            }
            if early.is_empty() && late.is_empty() && frame.place == after.place {
                continue;
            }
            self.wrong.push(format!(
                "{name} at {from} to {}, frame {}: {} of {} elements out of place, {:?} not {:?}, toolbar {} not {}",
                self.width,
                index + 1,
                early.len().max(late.len()),
                after.outlines.len(),
                &early[..early.len().min(3)],
                &late[..late.len().min(3)],
                frame.place,
                after.place,
            ));
        }
    }

    fn with(
        &mut self,
        f: impl FnOnce(&mut WorkspaceWindow, &mut Window, &mut Context<WorkspaceWindow>),
    ) {
        self.handle.update(&mut self.view, f).unwrap();
    }

    fn run(&mut self, action: Action) {
        self.with(|w, window, cx| w.run_guarded(action, window, cx));
    }

    fn viewer_action(&mut self, action: Action) {
        self.with(|w, window, cx| w.dispatch_viewer_action(action, Origin::Platform, window, cx));
    }

    fn show(&mut self, tab: &str) {
        self.with(|w, window, cx| w.activate(tab, window, cx));
    }

    fn close_front(&mut self) {
        self.with(|w, window, cx| {
            let tab = w.model.active_tab().unwrap().clone();
            w.close_tab(&tab, window, cx);
        });
    }

    fn resize(&mut self, width: f32) {
        // A window has whole device pixels.
        self.width = self
            .view
            .update(|window, _| f32::from(window.pixel_snap(px(width))));
        self.view.simulate_resize(size(px(self.width), px(800.)));
    }

    /// The window's widths up and down again.
    fn sweep(&mut self, state: &str) {
        let widths = [
            480., 540., 560., 640., 700., 760., 900., 1000., 1100., 1282., 1400., 1920.,
        ];
        for width in widths.into_iter().chain(widths.into_iter().rev()) {
            self.check(&format!("resize with {state}"), |rig| rig.resize(width));
        }
    }

    fn divider(&mut self) -> Point<Pixels> {
        self.handle
            .update(&mut self.view, |w, _, _| {
                let Node::Split { id, .. } = &w.model.layout else {
                    panic!("the window is not split");
                };
                w.split_divider_center_for_test(id)
            })
            .unwrap()
            .unwrap()
    }

    /// Drags the divider from where it is through `stops` and drops it.
    fn drag_divider(&mut self, stops: impl IntoIterator<Item = f32>) {
        let mut at = self.divider();
        self.settle();
        self.view
            .simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        for x in stops {
            at.x = px(x);
            self.check("drag the divider", |rig| {
                rig.view
                    .simulate_mouse_move(at, MouseButton::Left, Modifiers::none())
            });
        }
        self.view
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    }

    fn finish(self) {
        std::fs::remove_dir_all(&self.root).unwrap();
        assert!(
            self.wrong.is_empty(),
            "{} wrong frames:\n{}",
            self.wrong.len(),
            self.wrong.join("\n")
        );
    }

    fn whiteboard(&mut self, start: impl FnOnce(&mut Self)) {
        let folder = std::env::temp_dir().join(crate::whiteboard::WHITEBOARD_DIRECTORY_NAME);
        let files = || {
            std::fs::read_dir(&folder)
                .into_iter()
                .flatten()
                .map(|entry| entry.unwrap().path())
                .collect::<HashSet<_>>()
        };
        let old = files();
        start(self);
        // Opening it waits for the background executor, so the reader can be put in place now.
        let readers = self.view.read(|cx| cx.global::<Session>().readers.clone());
        let made: Vec<_> = files().difference(&old).cloned().collect();
        let opened: Vec<_> = made
            .iter()
            .map(|path| readers.inert_pdf(path.clone(), PAGE))
            .collect();
        assert!(!opened.is_empty(), "no whiteboard was made");
        self.view.run_until_parked();
        for path in made {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[gpui::test]
fn the_first_frame_after_a_change_is_the_settled_one(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("first-frame");
    let mut rig = Rig::new(root.clone(), cx);
    let (pdf, djvu, scan) = (rig.pdf.clone(), rig.djvu.clone(), rig.scan.clone());
    let sidebar = Action::Reader(Command::ToggleSidebar);
    let review = Action::Reader(Command::ToggleTextReview);

    for width in WIDTHS {
        rig.check("resize", |rig| rig.resize(width));
        for (name, action) in [
            ("split right", Action::SplitRight),
            ("split down", Action::SplitDown),
            ("new pane right", Action::NewPaneRight),
        ] {
            rig.check(name, |rig| rig.run(action));
            for change in ["maximize", "restore"] {
                rig.check(&format!("{change} {name}"), |rig| {
                    rig.run(Action::MaximizePane)
                });
            }
            rig.check(&format!("close {name}"), Rig::close_front);
        }
        rig.check("new whiteboard", |rig| {
            rig.whiteboard(|rig| rig.run(Action::NewWhiteboard))
        });
        rig.check("close whiteboard", Rig::close_front);
        rig.check("split with whiteboard", |rig| {
            rig.whiteboard(|rig| {
                rig.with(|w, window, cx| w.run_split_choice(SplitChoice::NewWhiteboard, window, cx))
            })
        });
        rig.check("close split whiteboard", Rig::close_front);
        for (name, action) in [("sidebar", sidebar), ("review", review)] {
            rig.check(&format!("open {name}"), |rig| rig.viewer_action(action));
            rig.check(&format!("close {name}"), |rig| rig.viewer_action(action));
        }
        rig.check("open the search sidebar", |rig| {
            rig.viewer_action(Action::Find)
        });
        rig.check("close the search sidebar", |rig| rig.viewer_action(sidebar));
        rig.check("open assistant", |rig| rig.run(Action::ToggleAssistant));
        rig.check("close assistant", |rig| rig.run(Action::ToggleAssistant));

        rig.check("PDF to DjVu", |rig| rig.show(&djvu));
        rig.check("DjVu to Start", |rig| rig.run(Action::NewTab));
        rig.check("Start to Settings", |rig| {
            rig.viewer_action(Action::Reader(Command::Settings))
        });
        rig.check("Settings to Combine", |rig| rig.run(Action::CombineFiles));
        rig.check("close Combine", Rig::close_front);
        rig.with(|w, window, cx| {
            let front = w.model.active_tab().unwrap().clone();
            if w.tabs[&front].read(cx).is_settings_page() {
                w.close_tab(&front, window, cx);
            }
        });
        rig.check("to the scan", |rig| rig.show(&scan));
        for name in ["open scan cleanup", "close scan cleanup"] {
            rig.check(name, |rig| {
                rig.viewer_action(Action::Reader(Command::ScanCleanup))
            });
        }
        rig.show(&pdf);
    }

    rig.sweep("a PDF");
    rig.viewer_action(sidebar);
    rig.sweep("the sidebar");
    rig.viewer_action(review);
    rig.sweep("the sidebar and review");
    rig.viewer_action(sidebar);
    rig.sweep("review");
    rig.viewer_action(review);
    rig.run(Action::ToggleAssistant);
    rig.sweep("the assistant");
    rig.run(Action::ToggleAssistant);
    rig.run(Action::SplitRight);
    rig.sweep("a split");
    rig.resize(1400.);
    rig.settle();
    for sidebar_open in [false, true] {
        if sidebar_open {
            rig.viewer_action(sidebar);
        }
        rig.drag_divider([600., 460., 330., 800., 1000.]);
        rig.sweep("an uneven split");
    }
    rig.resize(1100.);
    rig.check("fill the screen", |rig| {
        rig.view.update(|window, _| window.toggle_fullscreen())
    });
    rig.check("leave full screen", |rig| {
        rig.view.update(|window, _| window.toggle_fullscreen())
    });
    rig.viewer_action(sidebar);
    rig.close_front();

    rig.show(&djvu);
    rig.sweep("a DjVu file");
    rig.viewer_action(sidebar);
    rig.sweep("a DjVu file and the sidebar");
    rig.viewer_action(sidebar);
    rig.show(&scan);
    rig.viewer_action(Action::Reader(Command::ScanCleanup));
    rig.sweep("scan cleanup");
    rig.viewer_action(Action::Reader(Command::ScanCleanup));
    rig.run(Action::NewTab);
    rig.sweep("Start");
    rig.viewer_action(Action::Reader(Command::Settings));
    rig.sweep("Settings");
    rig.close_front();
    rig.run(Action::CombineFiles);
    rig.sweep("Combine");
    rig.close_front();
    rig.run(Action::TaskManager);
    rig.sweep("Task Manager");
    rig.close_front();
    rig.show(&pdf);

    let shared = rig.view.read(|cx| {
        rig.handle.read(cx).unwrap().tabs[&pdf]
            .read(cx)
            .shared()
            .unwrap()
            .clone()
    });
    for width in [480., 1100., 1400.] {
        rig.resize(width);
        rig.viewer_action(sidebar);
        for step in [4, 0] {
            rig.check("interface size", |rig| {
                rig.view
                    .update(|_, cx| Settings::set_preference(PreferenceEdit::UiScale(step), cx))
            });
        }
        for code in ["de", "ru", "en"] {
            rig.check("language", |rig| {
                rig.view.update(|_, cx| {
                    Settings::set_preference(PreferenceEdit::Locale(language(code)), cx)
                })
            });
        }
        rig.viewer_action(sidebar);
        for saving in [true, false] {
            rig.check("saving", |rig| {
                rig.view.update(|_, cx| {
                    shared.update(cx, |document, cx| {
                        document.saving = saving;
                        cx.notify();
                    })
                })
            });
        }
        let clean = rig.view.read(|cx| shared.read(cx).edits.clone().unwrap());
        rig.check("first edit", |rig| {
            rig.view.update(|_, cx| {
                let mut next = clean.clone();
                let mut note = NoteDraft::sticky(0, PAGE, [100., 200.], "#ffd400").unwrap();
                note.text = "Note".into();
                next.accept_sticky(note).unwrap();
                shared.update(cx, |document, cx| document.set_edits(&pdf, next, cx));
            })
        });
        rig.view
            .update(|_, cx| shared.update(cx, |document, cx| document.set_edits(&pdf, clean, cx)));
    }

    for (cause, count) in UNFIXED.iter().zip(rig.known) {
        assert!(count > 0, "fixed, so take it off the list: {}", cause.0);
    }
    rig.finish();
}

/// The toolbar fits the pages to the area it computes before the layout. That area is the measured
/// one to the pixel, so a change of one pixel counts and the pages are fitted once.
#[gpui::test]
fn the_toolbar_knows_the_exact_page_area(cx: &mut TestAppContext) {
    let mut rig = Rig::new(crate::store::testing::scratch("page-area"), cx);
    for scale in [1., 1.25, 1.5, 2.] {
        rig.view.simulate_scale_factor_change(scale);
        for start in [480., 1100.] {
            for step in 0..12 {
                rig.check("one pixel wider", |rig| rig.resize(start + step as f32));
            }
        }
        for panel in [Command::ToggleSidebar, Command::ToggleTextReview] {
            rig.viewer_action(Action::Reader(panel));
            for step in 0..6 {
                let panel = format!("one pixel wider with {panel:?}");
                rig.check(&panel, |rig| rig.resize(1101. + step as f32));
                rig.check(&panel, |rig| rig.resize(701. + step as f32));
            }
            rig.viewer_action(Action::Reader(panel));
        }
        for split in [Action::SplitRight, Action::SplitDown] {
            rig.resize(1200.);
            rig.run(split);
            if split == Action::SplitRight {
                rig.drag_divider([348., 349., 350.5, 351., 477., 611., 733.]);
            }
            for step in 0..6 {
                rig.check("one pixel wider with a split", |rig| {
                    rig.resize(1200. + step as f32)
                });
            }
            rig.close_front();
        }
    }
    rig.finish();
}
