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

/// Every element's bounds, sorted.
type Outlines = Vec<[f32; 4]>;

/// What one frame shows: its elements, the zoom and page in the toolbar, and the page area those are
/// for beside the measured one.
#[derive(Clone, Default)]
pub(super) struct Frame {
    outlines: Outlines,
    place: String,
    areas: [(f64, f64); 2],
    /// Controls that overlap in a bar or leave it.
    crowded: Vec<[[f32; 4]; 2]>,
}

impl Frame {
    fn new(
        (outlines, crowded): (Outlines, Vec<[[f32; 4]; 2]>),
        workspace: &WorkspaceWindow,
        cx: &App,
    ) -> Self {
        let (place, areas) = place(workspace, cx);
        Self {
            outlines,
            place,
            areas,
            crowded,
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

const WIDTHS: [f32; 6] = [480., 700., 900., 1100., 1400., 1920.];

thread_local! {
    static FRAMES: RefCell<Option<Vec<Frame>>> = const { RefCell::new(None) };
}

/// Called as a frame starts: what a frame defers runs before the next frame.
pub(super) fn record(workspace: &Entity<WorkspaceWindow>, window: &mut Window, cx: &mut App) {
    if FRAMES.with_borrow(Option::is_some) {
        let workspace = workspace.clone();
        window.defer(cx, move |window, cx| {
            let workspace = workspace.read(cx);
            let frame = Frame::new(drawn(window, workspace, cx), workspace, cx);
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

/// The outlines of the frame, and what overlaps in its toolbars and tab strips.
fn drawn(window: &Window, workspace: &WorkspaceWindow, cx: &App) -> (Outlines, Vec<[[f32; 4]; 2]>) {
    let scale = window.scale_factor();
    let sides = |b: Bounds<gpui::ScaledPixels>| {
        [
            b.origin.x.as_f32() / scale,
            b.origin.y.as_f32() / scale,
            b.size.width.as_f32() / scale,
            b.size.height.as_f32() / scale,
        ]
    };
    // A disabled control is faded, and its outline with it; it has its place all the same.
    let quads = window.painted_quads();
    let mut outlines: Outlines = quads
        .iter()
        .filter(|quad| quad.border_color.alpha(1.) == gpui::red())
        .map(|quad| sides(quad.bounds))
        .collect();
    outlines.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut frame: Vec<_> = quads
        .iter()
        .filter(|quad| quad.border_color == gpui::red())
        .map(|quad| (sides(quad.bounds), sides(quad.content_mask.bounds)))
        .collect();
    frame.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let ui = evb_ui::Look::of(cx).scale(window);
    // Each side of an outline has its own clip, together they are what shows of the element.
    let mut shown: Vec<([f32; 4], [f32; 4])> = Vec::new();
    for (bounds, side) in &frame {
        match shown.last_mut() {
            Some((last, mask)) if last == bounds => *mask = around(mask, side),
            _ => shown.push((*bounds, *side)),
        }
    }
    let tab_rects: Vec<[f32; 4]> = if shell::fullscreen(window) {
        Vec::new()
    } else {
        workspace
            .shown_layout(window)
            .panes()
            .into_iter()
            .filter_map(|pane_id| workspace.model.pane(&pane_id))
            .flat_map(|pane| pane.tabs.iter())
            .filter_map(|tab| workspace.tab_bounds.get(tab))
            .map(|b| {
                [
                    f32::from(b.origin.x),
                    f32::from(b.origin.y),
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                ]
            })
            .collect()
    };
    let crowded = bar_overlaps(&shown, &tab_rects, ui, scale);
    (outlines, crowded)
}

fn bar_overlaps(
    shown: &[([f32; 4], [f32; 4])],
    tab_rects: &[[f32; 4]],
    ui: f32,
    scale: f32,
) -> Vec<[[f32; 4]; 2]> {
    let height = |height: f32| (height * ui).round();
    let toolbar = height(crate::ui::tokens::TOOLBAR_ROW_HEIGHT);
    let control = height(crate::ui::tokens::TOOLBAR_CONTROL_SIZE);
    let strip = height(crate::ui::tokens::TABBAR_HEIGHT);
    // A clip is rounded outward, so what it leaves may pass its own box by one device pixel.
    let inside = |a: &[f32; 4], b: &[f32; 4]| covers_within(a, b, 1. / scale + 0.01);
    let mut crowded = Vec::new();
    for (bar, bar_mask) in shown {
        let is_toolbar = (bar[3] - toolbar).abs() <= 1.;
        // Only classify a TABBAR_HEIGHT row as a tab strip when it actually holds a shown tab;
        // Start-page recent-file rows also contain 36 px `DOCUMENT_ICON_HEIGHT` name cells whose
        // overhanging SVG-parity file-type badge is intentional.
        let is_strip = (bar[3] - strip).abs() <= 1. && tab_rects.iter().any(|tab| meet(tab, bar));
        if bar[2] < 200. || !is_toolbar && !is_strip {
            continue;
        }
        // A settings row can be toolbar-height but scroll out of view above the status bar.
        let visible = common(bar, bar_mask);
        let mut controls: Vec<[f32; 4]> = Vec::new();
        for (bounds, mask) in shown {
            let seen = common(bounds, mask);
            if bounds[3] > bar[3] + 1. || !meet(&seen, &visible) {
                continue;
            }
            let cut = is_toolbar && (bounds[3] - control).abs() <= 0.5 && !covers(mask, bounds);
            if cut || !inside(bar, &seen) && !inside(&seen, bar) {
                crowded.push([visible, seen]);
            }
            for other in &controls {
                if meet(&seen, other) && !inside(&seen, other) && !inside(other, &seen) {
                    crowded.push([*other, seen]);
                }
            }
            controls.push(seen);
        }
    }
    crowded
}

#[test]
fn a_scrolled_row_only_overlaps_the_status_bar_where_painted() {
    let row = [144., 746.5, 368., 46.5];
    let status = [0., 770., 540., 30.];
    let check = |height| {
        let clip = [144., 746.5, 368., height];
        bar_overlaps(&[(row, clip), (status, status)], &[], 1., 2.)
    };
    assert!(check(23.5).is_empty());
    // The row counts as the bar and as a control in it, so the pair is there twice.
    assert!(check(46.5).contains(&[row, status]));
}

/// The smallest box with both `a` and `b` in it.
fn around(a: &[f32; 4], b: &[f32; 4]) -> [f32; 4] {
    let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
    let right = (a[0] + a[2]).max(b[0] + b[2]);
    let bottom = (a[1] + a[3]).max(b[1] + b[3]);
    [x, y, right - x, bottom - y]
}

/// The part of `a` inside `b`.
fn common(a: &[f32; 4], b: &[f32; 4]) -> [f32; 4] {
    let (x, y) = (a[0].max(b[0]), a[1].max(b[1]));
    let right = (a[0] + a[2]).min(b[0] + b[2]);
    let bottom = (a[1] + a[3]).min(b[1] + b[3]);
    [x, y, (right - x).max(0.), (bottom - y).max(0.)]
}

/// Whether `a` and `b` share more than their edges.
fn meet(a: &[f32; 4], b: &[f32; 4]) -> bool {
    [0, 1]
        .into_iter()
        .all(|side| a[side] + a[side + 2] > b[side] + 0.5 && b[side] + b[side + 2] > a[side] + 0.5)
}

/// Whether `b` is inside `a`.
fn covers(a: &[f32; 4], b: &[f32; 4]) -> bool {
    covers_within(a, b, 0.5)
}

/// Whether `b` is inside `a` or passes it by no more than `slack`.
fn covers_within(a: &[f32; 4], b: &[f32; 4], slack: f32) -> bool {
    [0, 1].into_iter().all(|side| {
        b[side] >= a[side] - slack && b[side] + b[side + 2] <= a[side] + a[side + 2] + slack
    })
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

pub(super) struct Rig {
    handle: WorkspaceHandle,
    pub(super) view: VisualTestContext,
    root: PathBuf,
    width: f32,
    wrong: Vec<String>,
    pdf: String,
    pub(super) djvu: String,
    scan: String,
}

impl Rig {
    pub(super) fn new(root: PathBuf, cx: &mut TestAppContext) -> Self {
        Self::new_with_recent(root, None, cx)
    }

    fn new_with_recent(
        root: PathBuf,
        recent: Option<crate::workspace::recent::Recent>,
        cx: &mut TestAppContext,
    ) -> Self {
        // A test reader sends no tiles, and a slow machine takes long for a change.
        crate::viewport::NO_LOADING_INDICATORS.set(true);
        cx.update(|cx| {
            let options = session::tests::test_session(cx);
            if let Some(recent) = recent {
                session::install(None, None, recent, options.clone(), (900., 672.), cx);
            }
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
            pdf: tabs[0].clone(),
            djvu: tabs[1].clone(),
            scan: tabs[2].clone(),
        }
    }

    pub(super) fn settle(&mut self) -> Frame {
        self.view.run_until_parked();
        let mut last = Frame::default();
        for _ in 0..6 {
            let frame = self.view.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                let root = window.root::<ui::Root>().flatten().unwrap();
                let workspace = workspace(root.read(cx));
                let workspace = workspace.read(cx);
                Frame::new(drawn(window, workspace, cx), workspace, cx)
            });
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
        let before = self.settle();
        self.check_from(&before, name, change);
    }

    /// `check` for a window that has settled in `before`. Returns what it settles in now.
    fn check_from(&mut self, before: &Frame, name: &str, change: impl FnOnce(&mut Self)) -> Frame {
        let from = self.width;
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
            if let Some([a, b]) = frame.crowded.first() {
                self.wrong.push(format!(
                    "{name} at {from} to {}, frame {}: {a:?} and {b:?} overlap in a bar",
                    self.width,
                    index + 1,
                ));
            }
            let early = missing(frame, &after);
            let late = missing(&after, frame);
            if early.is_empty() && late.is_empty() && frame.place == after.place
                || missing(frame, before).is_empty()
                    && missing(before, frame).is_empty()
                    && frame.place == before.place
            {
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
        after
    }

    pub(super) fn with(
        &mut self,
        f: impl FnOnce(&mut WorkspaceWindow, &mut Window, &mut Context<WorkspaceWindow>),
    ) {
        self.handle.update(&mut self.view, f).unwrap();
    }

    pub(super) fn run(&mut self, action: Action) {
        self.with(|w, window, cx| w.run_guarded(action, window, cx));
    }

    pub(super) fn viewer_action(&mut self, action: Action) {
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

    /// Each resize starts in the settled frame of the preceding one.
    fn resize_each(&mut self, name: &str, widths: impl IntoIterator<Item = f32>) {
        let mut shown = self.settle();
        for width in widths {
            shown = self.check_from(&shown, name, |rig| rig.resize(width));
        }
    }

    /// The window's widths up and down again.
    fn sweep(&mut self, state: &str) {
        let widths = [
            480., 540., 560., 640., 700., 760., 900., 1000., 1100., 1282., 1400., 1920.,
        ];
        self.resize_each(
            &format!("resize with {state}"),
            widths.into_iter().chain(widths.into_iter().rev()),
        );
    }

    fn divider(&mut self) -> Point<Pixels> {
        self.handle
            .update(&mut self.view, |w, window, _| {
                let Node::Split { id, .. } = &w.model.layout else {
                    panic!("the window is not split");
                };
                w.split_divider_center_for_test(id, window)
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

    pub(super) fn finish(self) {
        crate::viewport::NO_LOADING_INDICATORS.set(false);
        std::fs::remove_dir_all(&self.root).unwrap();
        assert!(
            self.wrong.is_empty(),
            "{} wrong frames:\n{}",
            self.wrong.len(),
            self.wrong.join("\n")
        );
    }

    fn whiteboard(&mut self, start: impl FnOnce(&mut Self)) {
        let folder = self.root.join(crate::whiteboard::WHITEBOARD_DIRECTORY_NAME);
        let files = || {
            std::fs::read_dir(&folder)
                .into_iter()
                .flatten()
                .map(|entry| entry.unwrap().path())
                .collect::<HashSet<_>>()
        };
        let old = files();
        // Only for this: with a profile, the Start page would show recent files.
        let root = self.root.clone();
        self.view
            .update(|_, cx| session::tests::use_profile(Some(root), cx));
        start(self);
        self.view
            .update(|_, cx| session::tests::use_profile(None, cx));
        // Opening it waits for the background executor, so the reader can be put in place now.
        let readers = self.view.read(|cx| cx.global::<Session>().readers.clone());
        let made: Vec<_> = files().difference(&old).cloned().collect();
        let opened: Vec<_> = made
            .iter()
            .map(|path| readers.inert_pdf(path.clone(), PAGE))
            .collect();
        assert!(!opened.is_empty(), "no whiteboard was made");
        self.view.run_until_parked();
    }
}

fn first_frame_rig(cx: &mut TestAppContext) -> Rig {
    cx.executor().allow_parking();
    Rig::new(crate::store::testing::scratch("first-frame"), cx)
}

fn check_first_frame_actions(rig: &mut Rig, widths: &[f32]) {
    let (pdf, djvu, scan) = (rig.pdf.clone(), rig.djvu.clone(), rig.scan.clone());
    let sidebar = Action::Reader(Command::ToggleSidebar);
    let review = Action::Reader(Command::ToggleTextReview);

    for &width in widths {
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
}

#[gpui::test]
fn first_frame_actions_at_narrow_widths(cx: &mut TestAppContext) {
    let mut rig = first_frame_rig(cx);
    let mid = WIDTHS.len() / 2;
    check_first_frame_actions(&mut rig, &WIDTHS[..mid]);
    rig.finish();
}

#[gpui::test]
fn first_frame_actions_at_wide_widths(cx: &mut TestAppContext) {
    let mut rig = first_frame_rig(cx);
    let mid = WIDTHS.len() / 2;
    rig.resize(WIDTHS[mid - 1]);
    rig.settle();
    check_first_frame_actions(&mut rig, &WIDTHS[mid..]);
    rig.finish();
}

#[gpui::test]
fn first_frame_pdf_panel_sweeps(cx: &mut TestAppContext) {
    let mut rig = first_frame_rig(cx);
    let sidebar = Action::Reader(Command::ToggleSidebar);
    let review = Action::Reader(Command::ToggleTextReview);
    rig.resize(*WIDTHS.last().unwrap());
    rig.settle();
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
    rig.finish();
}

#[gpui::test]
fn first_frame_split_and_fullscreen_sweeps(cx: &mut TestAppContext) {
    let mut rig = first_frame_rig(cx);
    let sidebar = Action::Reader(Command::ToggleSidebar);
    rig.resize(480.);
    rig.settle();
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
    rig.finish();
}

#[gpui::test]
fn first_frame_djvu_and_scan_sweeps(cx: &mut TestAppContext) {
    let mut rig = first_frame_rig(cx);
    let (djvu, scan) = (rig.djvu.clone(), rig.scan.clone());
    let sidebar = Action::Reader(Command::ToggleSidebar);
    rig.show(&djvu);
    rig.sweep("a DjVu file");
    rig.viewer_action(sidebar);
    rig.sweep("a DjVu file and the sidebar");
    rig.viewer_action(sidebar);
    rig.show(&scan);
    rig.viewer_action(Action::Reader(Command::ScanCleanup));
    rig.sweep("scan cleanup");
    rig.viewer_action(Action::Reader(Command::ScanCleanup));
    rig.finish();
}

#[gpui::test]
fn first_frame_tool_page_sweeps(cx: &mut TestAppContext) {
    let mut rig = first_frame_rig(cx);
    rig.resize(480.);
    rig.settle();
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
    rig.finish();
}

#[gpui::test]
fn first_frame_preferences_saving_and_edit(cx: &mut TestAppContext) {
    let mut rig = first_frame_rig(cx);
    let pdf = rig.pdf.clone();
    let sidebar = Action::Reader(Command::ToggleSidebar);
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

    rig.finish();
}

#[gpui::test]
fn a_split_drag_and_fractional_scale_preferences_settle_on_the_first_frame(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let mut rig = Rig::new(crate::store::testing::scratch("fractional-preferences"), cx);
    for (n, a) in [
        ("split", Action::SplitRight),
        ("max", Action::MaximizePane),
        ("restore", Action::MaximizePane),
    ] {
        rig.check(n, |r| r.run(a));
    }
    rig.drag_divider([600., 900.]);
    rig.check("close split", Rig::close_front);
    rig.resize_each("breakpoint", [480., 700., 1100., 1400., 480.]);
    rig.view.simulate_scale_factor_change(1.25);
    rig.check("scale", |r| r.resize(1100.));
    for p in [
        PreferenceEdit::UiScale(4),
        PreferenceEdit::UiScale(0),
        PreferenceEdit::Locale(language("de")),
        PreferenceEdit::Locale(language("en")),
    ] {
        rig.check("pref", |r| {
            r.view.update(|_, cx| Settings::set_preference(p, cx))
        });
    }
    rig.finish();
}

/// Windows enlarges everything by the display scale. The automatic size takes part of that back, by
/// the numbers of Stable (`useUiScale.ts`), and changes with the display.
#[gpui::test]
fn the_automatic_size_follows_the_display_scale(cx: &mut TestAppContext) {
    let mut rig = Rig::new(crate::store::testing::scratch("display-scale"), cx);
    rig.view.update(|window, cx| {
        window.activate_window();
        cx.global_mut::<Settings>().active.follow_display_for_test();
    });
    let size = |rig: &mut Rig, display: f32| {
        rig.view.simulate_scale_factor_change(display);
        rig.view.run_until_parked();
        rig.view
            .update(|window, cx| evb_ui::Look::of(cx).scale(window))
    };
    for (display, expected) in [
        (1., 1.),
        (1.25, 0.92),
        (1.5, 0.866_67),
        (1.75, 0.85),
        (3., 0.85),
        (1.25, 0.92),
    ] {
        let size = size(&mut rig, display);
        assert!((size - expected).abs() < 1e-4, "{display}: {size}");
    }
    // Reading the settings again does not lose the display.
    rig.view.update(|_, cx| Settings::reload(cx));
    let kept = rig
        .view
        .update(|window, cx| evb_ui::Look::of(cx).scale(window));
    assert!((kept - 0.92).abs() < 1e-4, "{kept}");
    // Windows' own text size enlarges the text and the controls, as far as the size "Large".
    for (percent, text, controls) in [(110, 1.1, 1.012), (225, 1.25, 1.15), (100, 1., 0.92)] {
        rig.view
            .update(|_, cx| Settings::set_text_size(percent, cx));
        rig.view.run_until_parked();
        let (shown, scale) = rig.view.update(|window, cx| {
            let look = evb_ui::Look::of(cx);
            (look.text_scale(), look.scale(window))
        });
        assert!((shown - text).abs() < 1e-4, "{percent}: {shown}");
        assert!((scale - controls).abs() < 1e-4, "{percent}: {scale}");
    }
    // A size the user chose is that size on every display.
    rig.view
        .update(|_, cx| Settings::set_preference(PreferenceEdit::UiScale(2), cx));
    rig.view.update(|_, cx| Settings::set_text_size(225, cx));
    assert_eq!(size(&mut rig, 1.5), 1.);
}

/// Two windows on displays of different scales each have the size for their own.
#[gpui::test]
fn every_window_has_the_automatic_size_of_its_own_display(cx: &mut TestAppContext) {
    let mut rig = Rig::new(crate::store::testing::scratch("two-displays"), cx);
    rig.view.update(|_, cx| {
        cx.global_mut::<Settings>().active.follow_display_for_test();
    });
    let toolbar = |view: &mut VisualTestContext| {
        view.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        view.debug_bounds("reader-toolbar").unwrap().size.height
    };
    let mut on = |scale: f32| {
        rig.view.simulate_scale_factor_change(scale);
        rig.view.run_until_parked();
        toolbar(&mut rig.view)
    };
    let (small, full) = (on(1.5), on(1.));
    assert!(small < full, "{small:?} {full:?}");

    rig.run(Action::MoveTabToNewWindow);
    rig.view.run_until_parked();
    let first = rig.handle.window_id();
    let second = rig
        .view
        .read(session::workspaces)
        .into_iter()
        .find(|window| window.window_id() != first)
        .unwrap();
    let mut other = VisualTestContext::from_window(second.window(), cx);
    other.simulate_scale_factor_change(1.5);
    other.run_until_parked();
    for _ in 0..2 {
        assert_eq!(toolbar(&mut rig.view), full);
        assert_eq!(toolbar(&mut other), small);
    }
}

/// The toolbar fits the pages to the area it computes before the layout. That area is the measured
/// one to the pixel, so a change of one pixel counts and the pages are fitted once.
#[gpui::test]
fn the_toolbar_knows_the_exact_page_area(cx: &mut TestAppContext) {
    let mut rig = Rig::new(crate::store::testing::scratch("page-area"), cx);
    for scale in [1., 1.25, 1.5, 2.] {
        rig.view.simulate_scale_factor_change(scale);
        rig.resize_each(
            "one pixel wider",
            (480..492).chain([481]).chain(1100..1112).map(|w| w as f32),
        );
        for panel in [Command::ToggleSidebar, Command::ToggleTextReview] {
            rig.viewer_action(Action::Reader(panel));
            rig.resize_each(
                &format!("one pixel wider with {panel:?}"),
                [1101., 1102.]
                    .into_iter()
                    .chain((0..6).flat_map(|step| [1101. + step as f32, 701. + step as f32])),
            );
            rig.viewer_action(Action::Reader(panel));
        }
        for split in [Action::SplitRight, Action::SplitDown] {
            rig.resize(1200.);
            rig.run(split);
            if split == Action::SplitRight {
                rig.drag_divider([
                    348.5, 611., 346.5, 347., 347.5, 348., 348.5, 349., 349.5, 350.5, 351., 477.,
                    611., 733.,
                ]);
            }
            rig.resize_each(
                "one pixel wider with a split",
                (1200..1206).map(|w| w as f32),
            );
            rig.close_front();
        }
    }
    rig.finish();
}

/// A window that draws its own frame has a border inside its shadow. Pages fitted to an area with
/// the border and then to the one without it are resized twice in every frame, so no old picture
/// stays up until a zoomed page is sharp.
#[gpui::test]
fn the_page_area_leaves_out_the_border_of_a_drawn_frame(cx: &mut TestAppContext) {
    let mut rig = Rig::new(crate::store::testing::scratch("frame-border"), cx);
    let window = rig.handle.window();
    let left = gpui::Tiling {
        left: true,
        ..Default::default()
    };
    for scale in [1., 1.25, 1.5, 2.] {
        rig.view.simulate_scale_factor_change(scale);
        for tiling in [gpui::Tiling::default(), left, gpui::Tiling::tiled()] {
            let frame = gpui::Decorations::Client { tiling };
            rig.view.simulate_window_decorations_change(window, frame);
            for width in [700., 1100.] {
                rig.resize(width);
                let areas = rig.settle();
                assert!(areas.fits(), "{width} at {scale}: {:?}", areas.areas);
            }
        }
    }
    rig.finish();
}

/// The caption buttons take most of a narrow pane's strip.
#[gpui::test]
fn a_narrow_split_under_a_drawn_frame_keeps_its_strip_controls_apart(cx: &mut TestAppContext) {
    let mut rig = Rig::new(crate::store::testing::scratch("frame-strip"), cx);
    let window = rig.handle.window();
    let tiling = gpui::Tiling::tiled();
    let frame = gpui::Decorations::Client { tiling };
    rig.view.simulate_window_decorations_change(window, frame);
    rig.run(Action::SplitRight);
    for width in [480., 500., 540., 600., 700.] {
        rig.resize(width);
        let crowded = rig.settle().crowded;
        assert!(crowded.is_empty(), "{width}: {crowded:?}");
    }
    rig.finish();
}

type Tab = (String, Entity<Viewer>);

/// Two documents opened together, whose readers never answer: the one in front and the one behind.
fn two_waiting_documents(
    root: &std::path::Path,
    cx: &mut TestAppContext,
) -> (
    WorkspaceHandle,
    VisualTestContext,
    [Tab; 2],
    std::sync::mpsc::Receiver<()>,
) {
    let (wake, requests) = std::sync::mpsc::sync_channel(1);
    cx.update(|cx| {
        let options = session::tests::test_session(cx);
        let seeds = ["behind.pdf", "front.pdf"].map(|name| {
            let path = root.join(name);
            std::fs::write(&path, format!("%PDF-1.4\n%{name}\n")).unwrap();
            let readers = &cx.global::<Session>().readers;
            Seed::opened(Ok(readers.unanswered_pdf_pages(
                path,
                vec![PAGE; 3],
                wake.clone(),
            )))
        });
        open(options, seeds.into(), None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| session::workspaces(cx)[0]);
    let mut view = VisualTestContext::from_window(handle.window(), cx);
    let (front, behind) = view.read(|cx| {
        let workspace = handle.read(cx).unwrap();
        let front = workspace.model.active_tab().unwrap().clone();
        let behind = (workspace.tabs.keys().find(|id| **id != front)).unwrap();
        let tab = |id: &String| (id.clone(), workspace.tabs[id].clone());
        (tab(&front), tab(behind))
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    (handle, view, [front, behind], requests)
}

/// Answers what `viewer` asked for, and draws the window.
fn deliver(viewer: &Entity<Viewer>, view: &mut VisualTestContext) {
    viewer.update(view, |viewer, cx| viewer.upload_planned_tiles_for_test(cx));
    view.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    view.run_until_parked();
}

/// The one behind draws its first view after the one in front has shown its own, so the first
/// switch to it shows the page at once.
#[gpui::test]
fn a_tab_opened_behind_has_its_first_page_ready(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("opened-behind");
    let (handle, mut view, [front, behind], _requests) = two_waiting_documents(&root, cx);
    deliver(&front.1, &mut view);
    view.read(|cx| assert!(front.1.read(cx).painted_a_page_for_test()));
    deliver(&behind.1, &mut view);
    view.read(|cx| assert!(behind.1.read(cx).first_view_ready_for_test()));

    handle
        .update(&mut view, |w, window, cx| w.activate(&behind.0, window, cx))
        .unwrap();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.read(|cx| {
        let viewer = behind.1.read(cx);
        assert!(
            viewer.painted_a_page_for_test(),
            "the first frame has the page"
        );
    });
    let _ = std::fs::remove_dir_all(root);
}

/// A chosen tab whose page is not drawn yet leaves what is on screen, a document or the Settings,
/// until it is. Closed meanwhile, it is forgotten.
fn a_chosen_tab_waits(from_settings: bool, closes: bool, cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("chosen-waits");
    let (handle, mut view, [front, behind], _requests) = two_waiting_documents(&root, cx);
    deliver(&front.1, &mut view);
    if from_settings {
        view.update(|_, cx| {
            session::run_in_window(
                crate::shell::commands::Action::Reader(crate::shell::catalog::Command::Settings),
                cx,
            );
        });
        view.run_until_parked();
    }
    let active = |view: &VisualTestContext| {
        view.read(|cx| handle.read(cx).unwrap().model.active_tab().cloned())
    };
    let shown = active(&view);
    assert_ne!(shown.as_ref(), Some(&behind.0));
    handle
        .update(&mut view, |w, window, cx| w.activate(&behind.0, window, cx))
        .unwrap();
    for _ in 0..2 {
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.run_until_parked();
        assert_eq!(active(&view), shown, "the page is not drawn yet");
    }
    if closes {
        handle
            .update(&mut view, |w, window, cx| {
                w.remove_tab(&behind.0, window, cx)
            })
            .unwrap();
        view.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(active(&view), shown);
    } else {
        deliver(&behind.1, &mut view);
        assert_eq!(active(&view), Some(behind.0.clone()));
        view.read(|cx| assert!(behind.1.read(cx).painted_a_page_for_test()));
    }
    let _ = std::fs::remove_dir_all(root);
}

#[gpui::test]
fn a_chosen_tab_waits_behind_a_document_until_its_page_is_drawn(cx: &mut TestAppContext) {
    a_chosen_tab_waits(false, false, cx);
}

#[gpui::test]
fn a_chosen_tab_waits_behind_the_settings_until_its_page_is_drawn(cx: &mut TestAppContext) {
    a_chosen_tab_waits(true, false, cx);
}

#[gpui::test]
fn a_chosen_tab_closed_while_it_waits_is_forgotten(cx: &mut TestAppContext) {
    a_chosen_tab_waits(false, true, cx);
}

/// Drawn behind another tab and then the window changes its size: what it has no longer fits.
#[gpui::test]
fn a_chosen_tab_waits_for_its_page_in_the_size_of_the_window_now(cx: &mut TestAppContext) {
    let root = crate::store::testing::scratch("chosen-resized");
    let (handle, mut view, [front, behind], _requests) = two_waiting_documents(&root, cx);
    deliver(&front.1, &mut view);
    deliver(&behind.1, &mut view);
    view.read(|cx| assert!(behind.1.read(cx).first_view_ready_for_test()));
    view.simulate_resize(gpui::size(px(1700.), px(1000.)));
    view.run_until_parked();
    deliver(&front.1, &mut view);

    let active = |view: &VisualTestContext| {
        view.read(|cx| handle.read(cx).unwrap().model.active_tab().cloned())
    };
    handle
        .update(&mut view, |w, window, cx| w.activate(&behind.0, window, cx))
        .unwrap();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(active(&view), Some(front.0.clone()));
    deliver(&behind.1, &mut view);
    assert_eq!(active(&view), Some(behind.0.clone()));
    view.read(|cx| assert!(behind.1.read(cx).painted_a_page_for_test()));
    let _ = std::fs::remove_dir_all(root);
}

/// The Start page with populated recent files (including an unavailable entry that
/// shows "Remove unavailable") settles on its very first frame across window widths.
#[gpui::test]
fn start_page_with_recent_files_settles_on_the_first_frame(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("first-frame-recent");
    let profile = root.join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let mut recent = crate::workspace::recent::Recent::load(Some(&profile), false).unwrap();
    let gone = root.join("missing.pdf");
    for path in [
        root.join("first.pdf"),
        root.join("second.pdf"),
        gone.clone(),
    ] {
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        assert!(recent.opened(&path).unwrap());
    }
    std::fs::remove_file(&gone).unwrap();

    let mut rig = Rig::new_with_recent(root, Some(recent), cx);
    let pdf = rig.pdf.clone();
    rig.view.read(|cx| {
        assert_eq!(session::recent_entries(cx).len(), 3);
        assert!(session::has_gone_recent(cx));
    });
    for width in WIDTHS {
        rig.check("resize", |rig| rig.resize(width));
        rig.check("PDF to Start with recent files", |rig| {
            rig.run(Action::NewTab)
        });
        rig.check("Start with recent files to Settings", |rig| {
            rig.viewer_action(Action::Reader(Command::Settings))
        });
        rig.with(|w, window, cx| {
            let front = w.model.active_tab().unwrap().clone();
            if w.tabs[&front].read(cx).is_settings_page() {
                w.close_tab(&front, window, cx);
            }
        });
        rig.show(&pdf);
    }
    rig.run(Action::NewTab);
    rig.sweep("Start with recent files");
    rig.finish();
}

fn beside(cx: &mut TestAppContext) -> Rig {
    let mut rig = Rig::new(crate::store::testing::scratch("beside"), cx);
    rig.settle();
    let pdf = rig.pdf.clone();
    rig.with(|w, _, cx| w.tabs[&pdf].update(cx, Viewer::upload_planned_tiles_for_test));
    rig.settle();
    rig
}

fn open_slow(rig: &mut Rig) {
    let path = rig.root.join("slow.pdf");
    std::fs::write(&path, b"%PDF-1.4\n%slow\n").unwrap();
    rig.with(|w, window, cx| {
        let opened = cx.global::<Session>().readers.inert_pdf(path, PAGE);
        w.open_document(opened, false, true, None, window, cx);
    });
    rig.settle();
    rig.with(|w, _, _| assert_eq!(w.placed_tabs(), 3));
}

#[gpui::test]
fn beside_a_slow_file_gets_its_own_tab_within_one_second(cx: &mut TestAppContext) {
    let mut rig = beside(cx);
    open_slow(&mut rig);
    rig.view.executor().advance_clock(Duration::from_secs(1));
    rig.settle();
    rig.with(|w, _, _| assert!(w.title.contains("slow.pdf"), "{}", w.title));
    rig.finish();
}

fn keep_focus(cx: &mut TestAppContext, close: bool) {
    let mut rig = beside(cx);
    let pdf = rig.pdf.clone();
    rig.with(|w, _, cx| {
        w.tabs[&pdf].update(cx, |v, cx| {
            assert!(v.begin_stroke_for_test(cx) && v.end_stroke_for_test(cx));
        })
    });
    open_slow(&mut rig);
    if close {
        rig.with(|w, window, cx| assert!(!w.try_close(window, cx)));
    } else {
        rig.viewer_action(Action::Find);
        rig.settle();
        rig.view.simulate_keystrokes("a");
    }
    rig.settle();
    let focus = rig.view.update(|window, cx| window.focused(cx).unwrap());
    rig.with(|w, _, cx| {
        w.opening_for_test()
            .update(cx, Viewer::upload_planned_tiles_for_test)
    });
    rig.settle();
    rig.with(|w, window, cx| {
        assert_eq!(w.placed_tabs(), 4);
        assert_eq!(
            w.tabs[&pdf].read(cx).deciding_close(),
            close.then_some(Scope::Window)
        );
        assert_eq!(w.model.active_tab(), Some(&pdf));
        assert!(focus.is_focused(window));
    });
    rig.finish();
}

#[gpui::test]
fn beside_typing_keeps_the_keyboard(cx: &mut TestAppContext) {
    keep_focus(cx, false);
}

#[gpui::test]
fn beside_the_unsaved_question_keeps_the_keyboard(cx: &mut TestAppContext) {
    keep_focus(cx, true);
}

#[gpui::test]
fn beside_another_open_finds_the_waiting_file(cx: &mut TestAppContext) {
    let mut rig = beside(cx);
    open_slow(&mut rig);
    let grant = crate::application::grant::Grant::acquire(rig.root.join("slow.pdf")).unwrap();
    rig.with(|w, window, cx| assert!(w.reveal(&grant, false, window, cx)));
    rig.finish();
}

#[gpui::test]
fn beside_a_switch_never_marks_the_old_page(cx: &mut TestAppContext) {
    let mut rig = beside(cx);
    let pdf = rig.pdf.clone();
    rig.run(Action::NewTab);
    crate::viewport::SLOW_FILES.set(true);
    rig.with(|w, window, cx| w.open_prepared("waiting.pdf".into(), false, None, window, cx));
    crate::viewport::SLOW_FILES.set(false);
    rig.show(&pdf);
    rig.viewer_action(Action::Draw);
    rig.settle();
    rig.run(Action::PreviousTab);
    rig.settle();
    rig.view.simulate_mouse_down(
        point(px(550.), px(400.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    rig.with(|w, _, cx| assert!(!w.tabs[&pdf].read(cx).has_active_stroke_for_test()));
    rig.finish();
}
