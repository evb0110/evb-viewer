//! Cross-window checks for the shared scan base and the admitted edited copy.
use super::*;
use crate::{
    application::grant::Grant,
    engine::watch::{self, Seen},
    jobs::{self, files},
    layout::PageBox,
    pilot_edit::{NoteDraft, PilotEdit},
    store::{Store, drill::testing},
    viewport::{
        TabEvent,
        tab::tests::{self as tabs, test_tab},
    },
    workspace::document::SharedDocument,
};
use gpui::{AppContext, Entity, Render, Subscription, TestAppContext, WindowHandle};
use std::{
    cell::Cell,
    fs,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

const PAGE: PageBox = PageBox {
    view_box: [0., 0., 595., 842.],
    rotation: 0,
    user_unit: 1.,
};

struct Host {
    view: Entity<Viewer>,
    offered: Vec<Entity<SharedDocument>>,
    _output: Subscription,
}
impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.view.clone())
    }
}
struct Book {
    _dir: tempfile::TempDir,
    source: PathBuf,
    shared: Entity<SharedDocument>,
    grant: Grant,
    revision: String,
}
fn book(cx: &mut TestAppContext) -> Book {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("book.pdf");
    fs::write(&source, crate::whiteboard::build_blank_pdf(4)).unwrap();
    let grant = Grant::acquire(source.clone()).unwrap();
    let revision = crate::engine::file_revision(&source).unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    edits.import(Vec::new(), &revision).unwrap();
    edits.remember_content(u64::MAX);
    accept(&mut edits, "before");
    tabs::install(cx, None, Some(store));
    cx.update(crate::field::install);
    let shared = cx.update(|cx| {
        cx.new(|cx| {
            let mut doc = SharedDocument::new(source.clone(), revision.clone(), Some(edits), cx);
            doc.adopt_grant(&grant);
            doc.scan.load_state = crate::scan::review::LoadState::Loaded;
            doc.scan.options = Options {
                layout_mode: LayoutMode::ForceSingle,
                output_mode: OutputMode::Color,
                crop: false,
                match_page_size: false,
                skip_blank_pages: false,
                ..Default::default()
            };
            doc
        })
    });
    Book {
        _dir: dir,
        source,
        shared,
        grant,
        revision,
    }
}
fn accept(edits: &mut PilotEdit, text: &str) {
    let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
    note.text = text.into();
    edits.accept_sticky(note).unwrap();
}
fn window(
    book: &Book,
    id: &str,
    cx: &mut TestAppContext,
) -> (Entity<Host>, Entity<Viewer>, WindowHandle<Host>) {
    let (host, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| test_tab(id, book.shared.clone(), &book.grant, window, cx));
        let output = cx.subscribe(&view, |host: &mut Host, _, event: &TabEvent, _| {
            if let TabEvent::ScanOutput { document, .. } = event {
                host.offered.push(document.clone());
            }
        });
        Host {
            view,
            offered: Vec::new(),
            _output: output,
        }
    });
    let (view, handle) = visual.update(|window, cx| {
        let view = host.read(cx).view.clone();
        view.update(cx, |view, cx| {
            let opened = view.document.as_mut().unwrap();
            opened.revision = book.revision.clone().into();
            opened.pages = vec![PAGE; 4];
            book.shared
                .update(cx, |doc, _| doc.set_pages([PAGE; 4].into()));
            view.toggle_scan(window, cx);
            view.scan_set_preview_view_mode(PreviewViewMode::Cleaned, cx);
        });
        (view, window.window_handle().downcast::<Host>().unwrap())
    });
    (host, view, handle)
}
fn until(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "scan did not settle");
        cx.executor().advance_clock(preview::SETTLE);
        std::thread::yield_now();
    }
}
fn ready(view: &Entity<Viewer>, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.scan_refresh_preview(cx);
            v.scan_current_preview(cx)
                .is_some_and(|p| p.detected && !p.outputs.is_empty())
                && !v.scan.preview.is_waiting()
        })
    })
}
fn close(handle: WindowHandle<Host>, cx: &mut TestAppContext) {
    handle
        .update(cx, |host, window, cx| {
            host.view.update(cx, |v, cx| v.release(cx));
            window.remove_window();
        })
        .unwrap();
}
fn press(view: &Entity<Viewer>, cx: &mut TestAppContext) {
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            let displayed = v.scan_displayed_run_scope_for_test(cx);
            assert!(v.scan_start_displayed_run(&displayed, cx));
        })
    });
}
fn change(book: &Book, cx: &mut TestAppContext) {
    cx.update(|cx| {
        book.shared.update(cx, |doc, cx| {
            let mut edits = doc.edits.clone().unwrap();
            accept(&mut edits, "after");
            assert!(doc.set_edits("a", edits, cx));
        })
    });
}
fn copies(book: &Book, cx: &mut TestAppContext) -> (PathBuf, PathBuf) {
    let (_, read, snapshot) = cx.read(|cx| {
        let doc = book.shared.read(cx);
        doc.scan_preview_input(doc.scan_edit_generation()).unwrap()
    });
    let base = read.pin(|| true).unwrap();
    let copy = snapshot.scan_copy(&base, &jobs::Stop::default()).unwrap();
    (base.path().to_owned(), copy.path.clone())
}
fn notes(path: &std::path::Path) -> Vec<String> {
    let mut texts = PilotEdit::read_annotations(path)
        .unwrap()
        .into_iter()
        .filter_map(|e| e.fields["contents"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    texts.sort();
    texts
}
fn released(paths: &(PathBuf, PathBuf), cx: &mut TestAppContext) {
    until(cx, |_| {
        jobs::cleanup_done();
        !paths.0.exists() && !paths.1.exists()
    });
}
struct Hooks;
impl Drop for Hooks {
    fn drop(&mut self) {
        testing::clear();
        watch::set(None);
    }
}

#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn two_cleaned_windows_share_one_base_and_one_edit(cx: &mut TestAppContext) {
    let _hooks = Hooks;
    let base_count = Rc::new(Cell::new(0));
    let edits_count = Rc::new(Cell::new(0));
    testing::on("ocr-input", {
        let n = base_count.clone();
        move || {
            n.set(n.get() + 1);
            Ok(())
        }
    });
    watch::set(Some(Box::new({
        let n = edits_count.clone();
        move |event| {
            if event == Seen::Started("pdf-operation saveMutations".into()) {
                n.set(n.get() + 1);
            }
        }
    })));
    let book = book(cx);
    let (_a, a, a_window) = window(&book, "a", cx);
    let (_b, b, b_window) = window(&book, "b", cx);
    until(cx, |cx| ready(&a, cx) && ready(&b, cx));
    // The hooks are thread-local; test scheduler workers may run elsewhere.
    let observed = (base_count.get(), edits_count.get());
    assert!(observed.0 <= 1 && observed.1 <= 1);
    let paths = copies(&book, cx);
    assert_eq!(
        (base_count.get(), edits_count.get()),
        observed,
        "lookup must not create either copy"
    );
    assert_ne!(paths.0, paths.1);
    close(a_window, cx);
    cx.update(|cx| b.update(cx, |v, cx| v.scan_page_to(2, cx)));
    until(cx, |cx| ready(&b, cx));
    assert_eq!(
        cx.read(|cx| b.read(cx).scan_current_preview(cx).unwrap().key.page),
        2
    );
    assert_eq!(copies(&book, cx), paths);
    assert_eq!((base_count.get(), edits_count.get()), observed);
    close(b_window, cx);
    released(&paths, cx);
}

#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn closing_the_last_window_with_an_admitted_run_releases_both_copies(cx: &mut TestAppContext) {
    let book = book(cx);
    let (host, view, handle) = window(&book, "a", cx);
    until(cx, |cx| ready(&view, cx));
    let paths = copies(&book, cx);
    let mut lane = files::testing::Guard::new(1, Duration::from_secs(3600));
    lane.hold(book.source.clone());
    press(&view, cx);
    assert!(cx.read(|cx| book.shared.read(cx).scan.run.is_some()));
    assert_eq!(
        lane.waiting_for(&files::Lane::Folder(book.source.clone())),
        1
    );
    close(handle, cx); // Must return before the held drive can answer.
    lane.release();
    released(&paths, cx);
    cx.read(|cx| {
        let doc = book.shared.read(cx);
        assert_eq!(doc.views(), 0);
        assert!(doc.scan.run.is_none() && doc.scan.output.is_none());
        assert!(host.read(cx).offered.is_empty());
    });
}

#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn cleanup_pressed_while_the_base_is_waiting_freezes_the_accepted_notes(cx: &mut TestAppContext) {
    let book = book(cx);
    let mut lane = files::testing::Guard::new(1, Duration::from_secs(3600));
    lane.hold(book.source.clone());
    let (host, view, _handle) = window(&book, "a", cx);
    assert!(cx.read(|cx| !book.shared.read(cx).scan_base_ready()));
    press(&view, cx);
    assert!(cx.read(|cx| book.shared.read(cx).scan.has_queued_run()));
    change(&book, cx);
    lane.release();
    until(cx, |cx| cx.read(|cx| !host.read(cx).offered.is_empty()));
    cx.read(|cx| {
        assert_eq!(host.read(cx).offered.len(), 1);
        let output = host.read(cx).offered[0].read(cx);
        assert_eq!(notes(&output.view_path()), vec!["before".to_owned()]);
        assert!(
            !book.shared.read(cx).scan.has_queued_run() && book.shared.read(cx).scan.run.is_none()
        );
    });
}

#[gpui::test]
#[ignore = "requires evb-engine beside the test executable"]
fn a_late_preview_cannot_land_after_accepting_a_note(cx: &mut TestAppContext) {
    let book = book(cx);
    let (_host, view, _handle) = window(&book, "a", cx);
    until(cx, |cx| ready(&view, cx));
    let (old, rendered) = cx.update(|cx| {
        view.update(cx, |v, cx| {
            let rendered = v.scan.shown_rendered().unwrap().clone();
            v.scan_edit(|o| o.margins_mm.left_mm += 1., cx);
            v.scan_refresh_preview(cx);
            (v.scan.preview.wanted_key().unwrap().clone(), rendered)
        })
    });
    change(&book, cx);
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            assert!(v.scan_current_preview(cx).is_none());
            v.scan_refresh_preview(cx);
            assert_ne!(v.scan.preview.wanted_key(), Some(&old));
            assert!(!v.scan.preview.land(
                old,
                ScanPreview {
                    rendered: Some(rendered),
                    error: None
                }
            ));
        })
    });
    until(cx, |cx| ready(&view, cx));
    assert_eq!(
        notes(&copies(&book, cx).1),
        vec!["after".to_owned(), "before".to_owned()]
    );
}
