use super::*;

/// Hold the destination's durable write open. During that interval the two
/// windows refer to one tab, so neither may dispatch edits to its own view.
#[gpui::test]
fn moving_tab_rejects_edits_until_the_checkpoint_decides_ownership(cx: &mut gpui::TestAppContext) {
    use crate::{field, shell::settings::Settings};
    use gpui::AppContext;

    let root = crate::store::testing::scratch("moving-tab");
    let (sender, writes) = mpsc::channel();
    cx.update(|cx| {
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
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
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
                Job::Remove { .. } => None,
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
