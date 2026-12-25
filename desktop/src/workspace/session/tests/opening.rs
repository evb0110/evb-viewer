//! A tab whose file is still opening is taken: nothing else opens in it or drops it.
use super::*;
use crate::viewport::Viewer;
use futures::channel::oneshot;
use gpui::TestAppContext;

const PAGE: crate::layout::PageBox = crate::layout::PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};

type Gate = oneshot::Sender<Result<(), crate::engine::Error>>;

/// A window of its own whose only tab opens `path`, held back until the gate lets it go on.
fn window_that_opens(
    path: &Path,
    cx: &mut TestAppContext,
) -> (
    WorkspaceHandle,
    Entity<Viewer>,
    crate::viewport::Opened,
    Gate,
) {
    std::fs::write(path, b"%PDF-1.4\n").unwrap();
    let before = cx.read(workspaces);
    cx.update(|cx| {
        let options = cx.global::<Session>().options.clone();
        window::open(options, vec![], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| {
        let mut windows = workspaces(cx).into_iter();
        windows.find(|handle| !before.contains(handle)).unwrap()
    });
    let (viewer, reader, gate) = cx.update(|cx| {
        let viewer = handle.read(cx).unwrap().active_viewer().unwrap().clone();
        let readers = &cx.global::<Session>().readers;
        // The open finds this reader instead of starting the engine.
        let reader = readers.inert_pdf(path.to_owned(), PAGE);
        let gate = readers.push_open_gate();
        viewer.update(cx, |viewer, cx| viewer.open_path(path.to_owned(), cx));
        (viewer, reader, gate)
    });
    cx.run_until_parked();
    assert!(!cx.read(|cx| viewer.read(cx).has_document_or_cold()));
    (handle, viewer, reader, gate)
}

fn viewers(handle: WorkspaceHandle, cx: &TestAppContext) -> Vec<Entity<Viewer>> {
    cx.read(|cx| {
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        tabs.into_iter().map(|tab| tab.3.clone()).collect()
    })
}

fn titles(handle: WorkspaceHandle, cx: &TestAppContext) -> Vec<String> {
    let viewers = viewers(handle, cx);
    cx.read(|cx| {
        let mut titles: Vec<_> = viewers.iter().map(|v| v.read(cx).title(cx)).collect();
        titles.sort();
        titles
    })
}

/// The window has the opening tab and one more. The opening one has no title yet.
fn assert_beside(
    opening: &Entity<Viewer>,
    handle: WorkspaceHandle,
    fault: &str,
    cx: &TestAppContext,
) {
    let viewers = viewers(handle, cx);
    assert!(viewers.contains(opening), "{fault}");
    assert_eq!(viewers.len(), 2, "{fault}");
}

/// The file arrives in the tab it was opened in.
fn arrives(viewer: &Entity<Viewer>, title: &str, gate: Gate, cx: &mut TestAppContext) {
    let _ = gate.send(Ok(()));
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = viewer.read(cx);
        assert!(viewer.has_document_or_cold(), "{title} never opened");
        assert_eq!(viewer.title(cx), title);
    });
}

#[gpui::test]
fn a_reopened_tab_leaves_an_opening_tab_alone(cx: &mut TestAppContext) {
    let (root, _, mut view) = window_of("opening-reopen-closed", &["alpha.pdf", "beta.pdf"], cx);
    let _alpha = view.update(|_, cx| {
        let readers = &cx.global::<Session>().readers;
        readers.inert_pdf(root.join("alpha.pdf"), PAGE)
    });
    let first = view.read(|cx| workspaces(cx)[0]);
    first
        .update(&mut view, |w, window, cx| {
            let alpha = w.agent_tabs().1[0].0.clone();
            w.close_tab(&alpha, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    let (handle, opening, _reader, gate) = window_that_opens(&root.join("gamma.pdf"), cx);
    handle
        .update(cx, |w, window, cx| w.reopen_closed_tab(window, cx))
        .unwrap();
    cx.run_until_parked();
    let fault = "the reopened file took the tab of the one still opening";
    assert_beside(&opening, handle, fault, cx);
    arrives(&opening, "gamma.pdf", gate, cx);
    assert_eq!(titles(handle, cx), ["alpha.pdf", "gamma.pdf"]);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_moved_tab_leaves_an_opening_tab_alone(cx: &mut TestAppContext) {
    let (root, from, _view) = window_of("opening-move", &["alpha.pdf", "beta.pdf"], cx);
    let (handle, opening, _reader, gate) = window_that_opens(&root.join("gamma.pdf"), cx);
    from.update(cx, |w, window, cx| {
        let alpha = w.agent_tabs().1[0].0.clone();
        w.transfer(&alpha, window::Target::Window(handle), window, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let fault = "the arriving tab dropped the one still opening";
    assert_beside(&opening, handle, fault, cx);
    arrives(&opening, "gamma.pdf", gate, cx);
    assert_eq!(titles(handle, cx), ["alpha.pdf", "gamma.pdf"]);
    std::fs::remove_dir_all(root).unwrap();
}

/// Merging windows closes empty tabs, not one whose file is on its way.
#[gpui::test]
fn a_merge_does_not_drop_an_opening_tab(cx: &mut TestAppContext) {
    let (root, _, _view) = window_of("opening-merge", &["alpha.pdf"], cx);
    let (handle, opening, _reader, gate) = window_that_opens(&root.join("gamma.pdf"), cx);
    let beta = root.join("beta.pdf");
    std::fs::write(&beta, b"%PDF-1.4\n").unwrap();
    handle
        .update(cx, |w, window, cx| {
            let beta = cx.global::<Session>().readers.inert_pdf(beta, PAGE);
            w.open_document(beta, false, true, None, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_beside(&opening, handle, "a new tab opens beside it", cx);
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::MergeWindows), cx)
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        cx.read(workspaces).contains(&handle),
        "the merge dropped the tab still opening and closed its window"
    );
    assert!(viewers(handle, cx).contains(&opening));
    arrives(&opening, "gamma.pdf", gate, cx);
    std::fs::remove_dir_all(root).unwrap();
}

/// Settings, Combine and the Task Manager use an empty tab. One that opens a file is not empty.
#[gpui::test]
fn a_tool_page_gets_a_tab_beside_an_opening_one(cx: &mut TestAppContext) {
    let (root, _, _view) = window_of("opening-tool-page", &["alpha.pdf"], cx);
    let commands: [(&str, Box<dyn gpui::Action>); 3] = [
        ("settings", Box::new(crate::shell::commands::Preferences)),
        ("combine", Box::new(crate::shell::commands::CombineFiles)),
        ("tasks", Box::new(crate::shell::commands::TaskManager)),
    ];
    for (name, command) in commands {
        let file = format!("{name}.pdf");
        let (handle, opening, _reader, gate) = window_that_opens(&root.join(&file), cx);
        handle
            .update(cx, |_, window, cx| window.dispatch_action(command, cx))
            .unwrap();
        cx.run_until_parked();
        assert!(
            !cx.read(|cx| opening.read(cx).is_tool_page()),
            "{name} took the tab of the file still opening"
        );
        assert_eq!(viewers(handle, cx).len(), 2, "{name}");
        arrives(&opening, &file, gate, cx);
    }
    std::fs::remove_dir_all(root).unwrap();
}
