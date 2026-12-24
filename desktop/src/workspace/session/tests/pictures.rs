//! A picture being placed never blocks a command, and leaving it keeps it.
use super::*;
use crate::{engine, viewport::Viewer};
use gpui::{TestAppContext, VisualTestContext};
use std::path::PathBuf;

type Document = Entity<SharedDocument>;

const PAGE: crate::layout::PageBox = crate::layout::PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};

fn key(name: &str) -> String {
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    format!("{modifier}-{name}")
}

/// A one-page PDF the engine can read and write.
fn blank_pdf() -> Vec<u8> {
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>",
    ]
    .iter()
    .enumerate()
    {
        offsets.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let xref = pdf.len();
    pdf.extend(b"xref\n0 4\n0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    pdf.extend(format!("trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").bytes());
    pdf
}

struct Window<'a> {
    root: PathBuf,
    handle: WorkspaceHandle,
    tabs: Vec<String>,
    viewers: Vec<Entity<Viewer>>,
    documents: Vec<Document>,
    cx: &'a mut VisualTestContext,
}

/// A window on `count` clean PDFs, the first in front. Without `engine`, saving only settles.
fn open<'a>(name: &str, count: usize, engine: bool, cx: &'a mut TestAppContext) -> Window<'a> {
    let root = crate::store::testing::scratch(name);
    let documents = cx.update(|cx| {
        let options = test_session(cx);
        let (seeds, documents): (Vec<_>, Vec<_>) = (0..count)
            .map(|index| {
                let path = root.join(format!("{index}.pdf"));
                std::fs::write(&path, blank_pdf()).unwrap();
                let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), PAGE);
                let revision = engine::file_revision(&path).unwrap();
                let store = engine.then(|| Store::open(&root.join("store")).unwrap());
                let mut edits = PilotEdit::new(path.clone(), store);
                if !engine {
                    edits.set_fake_publish_for_test();
                }
                edits.import(vec![], &revision).unwrap();
                let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
                let mut seed = Seed::opened(Ok(opened));
                seed.tab.shared = Some(shared.clone());
                (seed, shared)
            })
            .unzip();
        if engine {
            // The writer is real. Each saved revision gets an inert reader before the tab reopens
            // it: a live one answers from its own thread, which the test scheduler refuses.
            let mut opened = Vec::new();
            cx.observe(&documents[0], move |shared, cx| {
                let shared = shared.read(cx);
                if shared.generation > opened.len() as u64 {
                    let readers = &cx.global::<Session>().readers;
                    opened.push(readers.inert_pdf(shared.view_path(), PAGE));
                }
            })
            .detach();
        }
        window::open(options, seeds, None, cx);
        documents
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let (tabs, viewers): (Vec<_>, Vec<_>) = handle
        .update(cx, |w, window, cx| {
            let tabs = w.agent_tabs().1.into_iter();
            let tabs: (Vec<String>, Vec<_>) =
                tabs.map(|tab| (tab.0.clone(), tab.3.clone())).unzip();
            assert!(w.activate_tab(&tabs.0[0], window, cx));
            tabs
        })
        .unwrap();
    let cx = VisualTestContext::from_window(handle.window(), cx).into_mut();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    Window {
        root,
        handle,
        tabs,
        viewers,
        documents,
        cx,
    }
}

impl Window<'_> {
    fn press(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    /// Insert Image by its shortcut, answered with a new picture file.
    fn insert(&mut self, seed: u8) {
        let path = self.root.join(format!("{seed}.png"));
        image::RgbaImage::from_pixel(16, 8, image::Rgba([seed, 42, 90, 255]))
            .save(&path)
            .unwrap();
        self.press(&key("shift-i"));
        assert!(self.cx.did_prompt_for_paths(), "Insert Image did nothing");
        self.cx
            .simulate_path_prompt_response(move |_| Some(vec![path]));
        self.cx.run_until_parked();
    }

    /// The pictures in the first document's history, and whether its file has unsaved changes.
    fn state(&self) -> (usize, bool) {
        self.cx.read(|cx| {
            let shared = self.documents[0].read(cx);
            (
                shared.edits.as_ref().unwrap().live().count(),
                self.viewers[0].read(cx).unsaved(cx),
            )
        })
    }

    fn asked(&self) -> bool {
        self.cx
            .read(|cx| self.viewers[0].read(cx).dialog_kind() == Some("confirm-close"))
    }

    fn end(self) {
        std::fs::remove_dir_all(self.root).unwrap();
    }
}

/// Six pictures by shortcut without Apply, then Save.
fn save_six(engine: bool, cx: &mut TestAppContext) -> (PathBuf, PathBuf) {
    let mut w = open(&format!("six-pictures-{engine}"), 1, engine, cx);
    for seed in 0..6 {
        w.insert(seed);
        assert_eq!(
            w.state(),
            (seed.into(), true),
            "the last one is being placed"
        );
    }
    w.press(&key("s"));
    assert_eq!(
        w.state(),
        (6, false),
        "Save writes the one being placed too"
    );
    (w.root.join("0.pdf"), w.root)
}

#[gpui::test]
fn six_pictures_by_shortcut_and_the_save_keep_all_six(cx: &mut TestAppContext) {
    let (_, root) = save_six(false, cx);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn six_pictures_by_shortcut_reach_the_saved_file(cx: &mut TestAppContext) {
    let (file, root) = save_six(true, cx);
    let saved = PilotEdit::read_annotations(&file).unwrap();
    assert_eq!(saved.len(), 6);
    assert!(
        saved
            .iter()
            .all(|entity| entity.kind == crate::history::annotations::Kind::PlacedImage)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn undo_takes_back_the_picture_being_placed_and_escape_throws_it_away(cx: &mut TestAppContext) {
    let mut w = open("picture-undo", 1, false, cx);
    w.insert(1);
    w.press(&key("z"));
    assert_eq!(w.state(), (0, false));
    w.press(&key("shift-z"));
    assert_eq!(w.state(), (1, true), "Redo brings back the undone picture");
    w.press(&key("z"));

    w.insert(2);
    w.press("escape");
    assert_eq!(w.state(), (0, false));
    w.press(&key("s"));
    assert_eq!(w.state(), (0, false), "nothing is left to save");
    w.end();
}

#[gpui::test]
fn another_tab_in_front_keeps_the_picture_being_placed(cx: &mut TestAppContext) {
    let mut w = open("picture-tab-change", 2, false, cx);
    w.insert(1);
    assert_eq!(w.state(), (0, true), "it already counts as unsaved");
    for tab in [1, 0] {
        w.handle
            .update(w.cx, |workspace, window, cx| {
                assert!(workspace.activate_tab(&w.tabs[tab], window, cx));
            })
            .unwrap();
        w.cx.run_until_parked();
        assert_eq!(w.state(), (1, true));
    }
    w.press("escape");
    assert_eq!(w.state(), (1, true), "nothing is being placed any more");
    w.end();
}

#[gpui::test]
fn moving_the_tab_takes_the_picture_being_placed_along(cx: &mut TestAppContext) {
    let mut w = open("picture-tab-move", 2, false, cx);
    w.insert(1);
    w.handle
        .update(w.cx, |workspace, window, cx| {
            workspace.transfer(&w.tabs[0], window::Target::NewWindow, window, cx);
        })
        .unwrap();
    w.cx.run_until_parked();
    assert_eq!(w.cx.read(|cx| workspaces(cx).len()), 2);
    let live = w.cx.read(|cx| {
        let shared = w.documents[0].read(cx);
        shared.edits.as_ref().unwrap().live().count()
    });
    assert_eq!(live, 1);
    w.end();
}

#[gpui::test]
fn closing_asks_about_the_picture_being_placed(cx: &mut TestAppContext) {
    let mut w = open("picture-close", 1, false, cx);
    w.insert(1);
    assert!(!w.cx.simulate_close());
    w.cx.run_until_parked();
    assert!(w.asked());
    assert_eq!(w.state(), (1, true));
    // Save changes.
    w.press("down enter");
    assert_eq!(
        w.cx.read(|cx| {
            let shared = w.documents[0].read(cx);
            (
                shared.edits.as_ref().unwrap().live().count(),
                shared.dirty(),
            )
        }),
        (1, false)
    );
    assert!(w.cx.read(|cx| workspaces(cx).is_empty()));
    w.end();
}
