use super::*;
use crate::{field, shell::settings::Settings};
use gpui::AppContext;

fn test_session(cx: &mut App) -> Options {
    cx.set_global(Settings::load(None));
    crate::application::install_test_workspace(cx);
    crate::assistant::runtime::install_with(None, true, vec![], cx);
    let options = Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        memory: None,
    };
    install(
        None,
        None,
        Recent::load(None, false).unwrap(),
        options.clone(),
        (900., 672.),
        cx,
    );
    options
}

/// Hold the destination's durable write open. During that interval the two
/// windows refer to one tab, so neither may dispatch edits to its own view.
#[gpui::test]
fn moving_tab_rejects_edits_until_the_checkpoint_decides_ownership(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("moving-tab");
    let (sender, writes) = mpsc::channel();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            closed: Default::default(),
            checkpoints: Checkpoints::new(Store::open(&root).unwrap()),
        });
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let path = root.join("moving.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf(path.clone(), vec![page]);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        let mut note =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        note.text = "Captured edit".into();
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        seed.tab.note = Some(note);
        window::open(options, vec![Seed::blank(), seed], None, cx);
    });
    cx.run_until_parked();
    let source = cx.read(|cx| workspaces(cx)[0]);
    let editor = |handle: WindowHandle<WorkspaceWindow>, cx: &mut gpui::TestAppContext| {
        handle
            .update(cx, |w, window, cx| {
                let (active, tabs) = w.agent_tabs();
                let viewer = tabs
                    .into_iter()
                    .find(|(id, ..)| Some(*id) == active)
                    .unwrap()
                    .3;
                let text = viewer.read(cx).note_draft(cx).unwrap().text;
                (window.is_action_available(&field::CommitNote, cx), text)
            })
            .unwrap()
    };
    assert_eq!(editor(source, cx), (true, "Captured edit".into()));
    for (success, draft) in [(false, "Captured edit"), (true, "Captured edity")] {
        source
            .update(cx, |workspace, window, cx| {
                let tab = workspace.agent_tabs().0.unwrap().clone();
                workspace.transfer(&tab, window::Target::NewWindow, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let destination = cx.read(|cx| {
            workspaces(cx)
                .into_iter()
                .find(|w| w.window_id() != source.window_id())
                .unwrap()
        });
        let receipt = writes
            .try_iter()
            .find_map(|job| match job {
                Job::Write { written, .. } => written,
                Job::Remove { .. } | Job::Barrier(_) => None,
            })
            .expect("destination checkpoint");
        for handle in [source, destination] {
            cx.simulate_keystrokes(handle.into(), "x");
            assert_eq!(
                editor(handle, cx),
                (false, draft.into()),
                "edit accepted during transfer"
            );
        }
        receipt.send(success).unwrap();
        cx.run_until_parked();
        let owner = if success { destination } else { source };
        assert_eq!(editor(owner, cx), (true, draft.into()));
        cx.simulate_keystrokes(owner.into(), "y");
        assert_eq!(editor(owner, cx), (true, format!("{draft}y")));
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// The combined output reached the store, but the reader could not acquire its first grant.
#[gpui::test]
fn held_combined_pdf_keeps_its_name_save_as_and_close_prompt(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("combine-access");
    let output = root.join("engine.pdf");
    let held = root.join("held.pdf");
    std::fs::write(&output, b"%PDF-1.4\n").unwrap();
    let working = cx.update(|cx| {
        let options = test_session(cx);
        let name = root.join("Combined.pdf");
        let edits =
            PilotEdit::generated_in(&Store::open(&root).unwrap(), name.clone(), &output).unwrap();
        let shared = document::recovered(name, edits, Default::default(), cx);
        let working = shared.read(cx).view_path();
        std::fs::rename(&working, &held).unwrap();
        let seed = Seed::of(crate::viewport::TabSeed {
            shared: Some(shared),
            ..Default::default()
        });
        window::open(options, vec![Seed::blank(), seed], None, cx);
        working
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let tab = handle
        .update(cx, |w, _, cx| {
            let (active, tabs) = w.agent_tabs();
            let viewer = tabs
                .into_iter()
                .find(|(id, ..)| Some(*id) == active)
                .unwrap()
                .3;
            let tab = viewer.read(cx);
            assert!(tab.settled() && !tab.opened_ok());
            assert_eq!(tab.title(cx), "Combined.pdf");
            assert!(tab.unsaved(cx) && !tab.vacant());
            viewer.clone()
        })
        .unwrap();

    let save_as = if cfg!(target_os = "macos") {
        "cmd-shift-s"
    } else {
        "ctrl-shift-s"
    };
    cx.simulate_keystrokes(handle.into(), save_as);
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();

    // Dismiss and choose Save in the regular close prompt. Cancelling the
    // picker keeps the same tab until the reader explicitly discards it.
    cx.simulate_keystrokes(handle.into(), "escape down enter");
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert!(cx.read(|cx| tab.read(cx).unsaved(cx)));
    std::fs::rename(&held, &working).unwrap();
    cx.simulate_keystrokes(handle.into(), "escape up enter");
    assert_eq!(
        handle.update(cx, |w, _, _| w.agent_tabs().1.len()).unwrap(),
        1
    );
    assert!(!working.exists());
    std::fs::remove_dir_all(root).unwrap();
}

/// Plays the checkpoint writer on the test thread: the test scheduler admits no other thread.
fn write_queued(writes: &mpsc::Receiver<Job>, checkpoints: &Checkpoints) {
    for job in writes.try_iter() {
        match job {
            Job::Write { window, stored, .. } => checkpoints.write(&window, &stored).unwrap(),
            Job::Remove { window, .. } => checkpoints.remove(&window).unwrap(),
            Job::Barrier(done) => {
                let _ = done.send(true);
            }
        }
    }
}

/// W42: a shutdown does not wait for the 400 ms checkpoint delay. Preservation writes the window's
/// pending checkpoint and the open note's latest drafts now, and the next start finds the note.
#[gpui::test]
fn preservation_writes_the_pending_checkpoint_and_note_at_once(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("shutdown-preserve");
    let store = Store::open(&root).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("note.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            closed: Default::default(),
            checkpoints: checkpoints.clone(),
        });
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf(path.clone(), vec![page]);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
        let mut note =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        note.text = "Unsaved at shutdow".into();
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        seed.tab.note = Some(note);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    cx.simulate_keystrokes(handle.into(), "n");
    write_queued(&writes, &checkpoints);
    // The window's checkpoint waits for its delay; the test clock does not advance.
    assert!(checkpoints.read_all().unwrap().is_empty());

    let result = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let preserved = preserve(cx);
        let result = result.clone();
        cx.spawn(async move |_| result.set(Some(preserved.await)))
            .detach();
    });
    for _ in 0..10 {
        cx.run_until_parked();
        write_queued(&writes, &checkpoints);
    }
    assert_eq!(
        result.get(),
        Some(true),
        "preservation settled with every write"
    );
    let found = checkpoints.read_all().unwrap();
    assert_eq!(found.len(), 1, "one window checkpoint");
    let stored = found[0].1.clone().unwrap().unwrap();
    let tab = &stored.workspace.tabs[0];
    let directory = stored
        .directories
        .get(&tab.tab_id)
        .expect("the tab names its drafts");
    assert!(checkpoint::holds_unsaved_work(store.root(), directory));
    let (_, notes) = PilotEdit::recover(
        path,
        &store,
        DocumentDirectory::open(&store, directory).unwrap(),
        &tab.tab_id,
        |_| Some(page),
    )
    .unwrap();
    let recovered = notes
        .values()
        .map(|note| note.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(recovered, ["Unsaved at shutdown"]);
    std::fs::remove_dir_all(root).unwrap();
}
