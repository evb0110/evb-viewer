//! Behavioral tests for bringing quit, taskbar-close, and update-restart
//! questions (and blocking reasons) to the front, falling back to OS attention
//! when the system refuses the front, and cancelling attention when resolved.
use super::*;
use crate::store::drill::testing as hooks;
use crate::workspace::attention::{self, Event as AttentionEvent};

fn activated(handle: WorkspaceHandle) -> Vec<AttentionEvent> {
    vec![
        AttentionEvent::ActivateApp,
        AttentionEvent::ActivateWindow(handle.window_id()),
    ]
}

fn refused_front(handle: WorkspaceHandle) -> Vec<AttentionEvent> {
    let mut events = activated(handle);
    events.push(AttentionEvent::RequestAttention(Some(handle.window_id())));
    events
}

fn is_active(view: &mut gpui::VisualTestContext) -> bool {
    view.update(|window, _| window.is_window_active())
}

fn confirm_close_focused(handle: WorkspaceHandle, view: &mut gpui::VisualTestContext) -> bool {
    let expected = handle
        .update(view, |workspace, _, cx| {
            workspace
                .active_viewer()
                .map(|viewer| viewer.read(cx).focus_handle(cx))
        })
        .unwrap();
    let actual = view.update(|window, cx| window.focused(cx));
    expected.is_some() && actual == expected
}

/// Opening a background quit with unsaved work activates the app and the right
/// window, moves keyboard focus into `ConfirmClose`, and handles a second Quit
/// while the question waits without swallowing it. Normal non-close activity
/// never triggers the front-and-attention owner.
#[gpui::test]
fn quit_from_background_activates_right_window_focuses_question_and_handles_second_quit(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("quit-in-front-two-windows");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        attention::testing::record(cx);
        let clean1 = root.join("clean1.pdf");
        let clean2 = root.join("clean2.pdf");
        std::fs::write(&clean1, b"%PDF-1.4\n").unwrap();
        std::fs::write(&clean2, b"%PDF-1.4\n").unwrap();
        let s1 = Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(clean1, page)));
        let s2 = Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(clean2, page)));
        let (_, dirty) = seed_dirty_for_restart(&root, "dirty.pdf", false, cx);
        window::open(options.clone(), vec![s1], None, cx);
        window::open(options, vec![s2, dirty], None, cx);
    });
    cx.run_until_parked();

    let windows = cx.read(workspaces);
    assert_eq!(windows.len(), 2);
    let (w1, w2) = (windows[0], windows[1]);
    let mut v1 = gpui::VisualTestContext::from_window(w1.window(), cx);
    let mut v2 = gpui::VisualTestContext::from_window(w2.window(), cx);

    // Keep clean2.pdf active in window 2 so dirty.pdf is behind another tab.
    w2.update(&mut v2, |w, window, cx| {
        let first = w.agent_tabs().1[0].0.clone();
        w.activate(&first, window, cx);
    })
    .unwrap();
    v2.run_until_parked();

    // Negative check: opening windows and switching tabs must never invoke the
    // front-and-attention owner.
    assert!(
        v2.read(attention::testing::events).is_empty(),
        "non-quit work must never steal front or request attention"
    );

    // Put both windows behind another app.
    v1.deactivate_window();
    v2.deactivate_window();
    v2.run_until_parked();
    assert!(!is_active(&mut v1));
    assert!(!is_active(&mut v2));

    // First Quit from background.
    v2.update(|_, cx| quit(cx));
    v2.run_until_parked();

    assert_eq!(front_title(w2, &mut v2), "dirty.pdf");
    assert!(
        questions(w2, &mut v2)
            .iter()
            .any(|(t, asks)| t == "dirty.pdf" && *asks)
    );
    assert_eq!(
        v2.update(|_, cx| attention::testing::take_events(cx)),
        activated(w2)
    );
    assert!(
        is_active(&mut v2),
        "window holding ConfirmClose must activate"
    );
    assert!(
        !is_active(&mut v1),
        "unrelated clean window must stay behind"
    );
    assert!(
        confirm_close_focused(w2, &mut v2),
        "keyboard focus must land inside ConfirmClose"
    );

    // Switch back to another app and trigger Quit a second time while ConfirmClose waits.
    v2.deactivate_window();
    v2.run_until_parked();
    assert!(!is_active(&mut v2));

    v2.update(|_, cx| quit(cx));
    v2.run_until_parked();

    assert_eq!(
        v2.update(|_, cx| attention::testing::take_events(cx)),
        activated(w2)
    );
    assert!(
        is_active(&mut v2),
        "second Quit must bring the waiting question back to front"
    );
    assert!(
        questions(w2, &mut v2)
            .iter()
            .any(|(t, asks)| t == "dirty.pdf" && *asks)
    );
    assert!(
        confirm_close_focused(w2, &mut v2),
        "second Quit must keep keyboard focus in ConfirmClose"
    );

    // Escape directly answers the focused ConfirmClose and cancels the quit.
    v2.simulate_keystrokes("escape");
    v2.run_until_parked();
    assert!(!questions(w2, &mut v2).iter().any(|(_, asks)| *asks));
    assert!(!v2.read(is_quitting));

    std::fs::remove_dir_all(root).unwrap();
}

/// When the OS refuses front activation, the owner requests persistent attention,
/// re-presents on a second Quit, and cancels attention on Cancel, manual window
/// activation, Save, or Discard.
#[gpui::test]
fn quit_front_refusal_requests_attention_and_cancels_on_answer_or_activation(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("quit-in-front-refusal");
    cx.update(|cx| {
        let options = test_session(cx);
        attention::testing::record(cx);
        attention::testing::set_refuse_front(true, cx);
        let (_, dirty) = seed_dirty_for_restart(&root, "report.pdf", true, cx);
        window::open(options, vec![dirty], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);

    // 1. Quit under front refusal -> attention requested; second Quit re-asserts; Escape cancels.
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| quit(cx));
    view.run_until_parked();
    assert!(!is_active(&mut view), "simulated OS refused front");
    assert!(view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        refused_front(handle)
    );

    view.update(|_, cx| quit(cx));
    view.run_until_parked();
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        refused_front(handle)
    );
    assert!(view.read(attention::testing::attention_active));

    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(!view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );
    assert!(!view.read(is_quitting));

    // 2. Manual activation cancels attention even before answering.
    view.update(|_, cx| quit(cx));
    view.run_until_parked();
    assert!(view.read(attention::testing::attention_active));
    view.update(|_, cx| attention::testing::take_events(cx));

    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    assert!(is_active(&mut view));
    assert!(!view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );
    view.simulate_keystrokes("escape");
    view.run_until_parked();

    // 3. Choosing Save cancels attention immediately when the save starts.
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| attention::testing::take_events(cx));
    view.update(|_, cx| quit(cx));
    view.run_until_parked();
    assert!(view.read(attention::testing::attention_active));
    view.update(|_, cx| attention::testing::take_events(cx));

    // Row 0 = Cancel, Row 1 = Save changes.
    view.simulate_keystrokes("down enter");
    view.run_until_parked();
    assert!(!gpui::TestAppContext::read(
        &view,
        attention::testing::attention_active
    ));
    assert!(
        gpui::TestAppContext::update(&view, attention::testing::take_events)
            .contains(&AttentionEvent::CancelAttention)
    );

    std::fs::remove_dir_all(root).unwrap();

    // 4. Choosing Discard cancels attention and finishes quitting.
    let root2 = crate::store::testing::scratch("quit-in-front-discard");
    cx.update(|cx| {
        let options = test_session(cx);
        attention::testing::record(cx);
        attention::testing::set_refuse_front(true, cx);
        let (_, dirty) = seed_dirty_for_restart(&root2, "notes.pdf", false, cx);
        window::open(options, vec![dirty], None, cx);
    });
    cx.run_until_parked();
    let handle2 = cx.read(|cx| workspaces(cx)[0]);
    let mut view2 = gpui::VisualTestContext::from_window(handle2.window(), cx);
    view2.deactivate_window();
    view2.run_until_parked();
    view2.update(|_, cx| quit(cx));
    view2.run_until_parked();
    assert!(view2.read(attention::testing::attention_active));
    view2.update(|_, cx| attention::testing::take_events(cx));

    // Row 0 = Cancel, Row 1 = Save changes, Row 2 = Don't Save.
    view2.simulate_keystrokes("down down enter");
    view2.run_until_parked();
    assert!(!gpui::TestAppContext::read(
        &view2,
        attention::testing::attention_active
    ));
    assert!(
        gpui::TestAppContext::update(&view2, attention::testing::take_events)
            .contains(&AttentionEvent::CancelAttention)
    );
    assert!(gpui::TestAppContext::read(&view2, workspaces).is_empty());

    std::fs::remove_dir_all(root2).unwrap();
}

/// Running jobs on Quit and macOS session-end (log-off) use the same owner.
#[gpui::test]
fn quit_with_running_job_and_mac_log_off_brings_question_to_front(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("quit-in-front-job", &["book.pdf"], cx);
    let (_job, stop) = view.update(|_, cx| extracts_from_closed(cx));
    view.update(|_, cx| attention::testing::record(cx));
    view.deactivate_window();
    view.run_until_parked();

    // Simulate macOS logout termination path (`LOG_OFF` + `session::quit`).
    view.update(|_, cx| {
        crate::application::shutdown::test_support::log_off();
        quit(cx);
    });
    view.run_until_parked();

    assert!(questions(handle, &mut view).iter().any(|(_, asks)| *asks));
    assert!(is_active(&mut view));
    assert!(confirm_close_focused(handle, &mut view));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        activated(handle)
    );

    // Cancel via Enter (row 0 = Cancel) keeps the running job alive.
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    assert!(!stop.stopped());
    assert!(!view.read(is_quitting));

    // Under front refusal, logout Quit asks for attention and cancels on Escape.
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| {
        attention::testing::set_refuse_front(true, cx);
        crate::application::shutdown::test_support::log_off();
        quit(cx);
    });
    view.run_until_parked();
    assert!(view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        refused_front(handle)
    );
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(!view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// `Decision::Blocked` on Quit no longer fails silently: invisible busy work
/// switches to the blocking tab, shows a persistent warning toast, brings the
/// window to front (with attention on refusal), and clears attention on dismiss;
/// an already-open blocking `ConfirmClose` switches to it without stacking a toast.
#[gpui::test]
fn quit_blocked_surfaces_blocking_tab_and_explains_reason(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("quit-in-front-blocked");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        attention::testing::record(cx);
        attention::testing::set_refuse_front(true, cx);
        let front = root.join("front.pdf");
        std::fs::write(&front, b"%PDF-1.4\n").unwrap();
        let s1 = Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(front, page)));
        let (_, busy) = seed_dirty_for_restart(&root, "busy.pdf", false, cx);
        window::open(options, vec![s1, busy], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);

    // Make busy.pdf busy while front.pdf is active and the window is behind.
    let (front_id, busy_viewer) = handle
        .update(&mut view, |w, window, cx| {
            let tabs = w.agent_tabs().1;
            let front_id = tabs[0].0.clone();
            let busy_viewer = tabs[1].3.clone();
            busy_viewer.update(cx, |v, _| v.set_editor_busy_for_test(true));
            w.activate(&front_id, window, cx);
            (front_id, busy_viewer)
        })
        .unwrap();
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| attention::testing::take_events(cx));

    // 1. Quit blocked by busy editor: switches to busy.pdf, shows close-blocked toast,
    // and requests attention when front is refused.
    view.update(|_, cx| quit(cx));
    view.run_until_parked();

    assert!(!view.read(is_quitting));
    assert_eq!(front_title(handle, &mut view), "busy.pdf");
    let toast_title = view.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .toasts()
            .read(cx)
            .item_for_test("close-blocked")
            .map(|item| item.title.clone())
    });
    assert_eq!(toast_title.as_deref(), Some("Document is busy"));
    assert!(view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        refused_front(handle)
    );

    // Dismissing the blocked-close notice cancels attention.
    handle
        .update(&mut view, |w, window, cx| {
            w.toasts().update(cx, |host, cx| {
                host.dismiss("close-blocked", window, cx);
            });
        })
        .unwrap();
    view.run_until_parked();
    assert!(!view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );

    // 2. Quit blocked by an already-open Scope::Tab ConfirmClose on an inactive tab:
    // switches to that tab, focuses the question, and does NOT push close-blocked.
    handle
        .update(&mut view, |w, window, cx| {
            busy_viewer.update(cx, |v, _| v.set_editor_busy_for_test(false));
            let busy_id = w.agent_tabs().1[1].0.clone();
            w.close_tab(&busy_id, window, cx);
            // Switch active tab back to front.pdf (Scope::Tab ConfirmClose stays open).
            w.activate(&front_id, window, cx);
        })
        .unwrap();
    view.update(|_, cx| attention::testing::set_refuse_front(false, cx));
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| attention::testing::take_events(cx));

    view.update(|_, cx| quit(cx));
    view.run_until_parked();

    assert_eq!(front_title(handle, &mut view), "busy.pdf");
    assert!(is_active(&mut view));
    assert!(confirm_close_focused(handle, &mut view));
    assert!(
        view.read(|cx| handle
            .read(cx)
            .unwrap()
            .toasts()
            .read(cx)
            .item_for_test("close-blocked")
            .is_none()),
        "existing ConfirmClose already explains why Quit stopped"
    );
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        activated(handle)
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// `quit_held` brings the notice window to the front, requests attention on front
/// refusal, and cancels attention when the held notice is dismissed.
#[gpui::test]
fn quit_held_surfaces_notice_window_and_cancels_attention_on_dismiss(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("quit-in-front-held");
    let checkpoints = Checkpoints::new(Store::open(&root).unwrap());
    let ledger = Ledger::new(checkpoints);
    let (sender, writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("book.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        attention::testing::record(cx);
        attention::testing::set_refuse_front(true, cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: ledger.clone(),
        });
        let opened = cx.global::<Session>().readers.inert_pdf(path, page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| attention::testing::take_events(cx));

    view.update(|_, cx| quit(cx));
    for _ in 0..8 {
        view.run_until_parked();
        for job in writes.try_iter() {
            hooks::on("manifest-temp-written", || {
                Err(std::io::ErrorKind::StorageFull.into())
            });
            ledger.perform(job);
        }
    }
    hooks::clear();

    assert!(view.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .toasts()
            .read(cx)
            .item_for_test("quit-preservation-held")
            .is_some()
    }));
    assert!(view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        refused_front(handle)
    );

    handle
        .update(&mut view, |w, window, cx| {
            w.toasts().update(cx, |host, cx| {
                host.dismiss("quit-preservation-held", window, cx);
            });
        })
        .unwrap();
    view.run_until_parked();
    assert!(!view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// Extraction without any open window requests windowless attention on Quit,
/// re-asserts on a second Quit, and cancels attention when extraction finishes
/// or when a window reopens.
#[gpui::test]
fn windowless_extraction_quit_requests_attention_and_cancels_when_resolved_or_reopened(
    cx: &mut gpui::TestAppContext,
) {
    let (root, handle, mut view) = window_of("quit-in-front-windowless", &["a.pdf"], cx);
    handle
        .update(&mut view, |_, window, _| window.remove_window())
        .unwrap();
    view.run_until_parked();
    cx.update(attention::testing::record);

    // 1. Reopening a window while waiting cancels both quit and attention.
    let (job1, _) = cx.update(extracts_from_closed);
    cx.update(quit);
    cx.run_until_parked();
    assert!(cx.read(is_quitting));
    assert!(cx.read(attention::testing::attention_active));
    assert_eq!(
        cx.update(attention::testing::take_events),
        vec![AttentionEvent::RequestAttention(None)]
    );

    // Second Quit re-asserts windowless attention.
    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(
        cx.update(attention::testing::take_events),
        vec![AttentionEvent::RequestAttention(None)]
    );

    cx.update(reopen);
    cx.run_until_parked();
    assert!(!cx.read(is_quitting));
    assert!(!cx.read(attention::testing::attention_active));
    assert_eq!(
        cx.update(attention::testing::take_events),
        vec![AttentionEvent::CancelAttention]
    );
    cx.update(|cx| extraction_ended(job1, cx));
    for w in cx.read(workspaces) {
        w.update(cx, |_, window, _| window.remove_window()).unwrap();
    }
    cx.run_until_parked();

    // 2. Finishing the extraction cancels attention and ends the quit.
    let (job2, _) = cx.update(extracts_from_closed);
    cx.update(quit);
    cx.run_until_parked();
    assert!(cx.read(attention::testing::attention_active));
    cx.update(attention::testing::take_events);

    cx.update(|cx| extraction_ended(job2, cx));
    cx.run_until_parked();
    assert!(cx.read(quit_ended));
    assert!(!cx.read(attention::testing::attention_active));
    assert_eq!(
        cx.update(attention::testing::take_events),
        vec![AttentionEvent::CancelAttention]
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// Update restart (`Scope::UpdateRestart` prompt and `RestartHeld`) uses the same
/// front-and-attention owner and cancels attention when cancelled or cleared.
#[gpui::test]
fn update_restart_prompt_and_held_bring_window_to_front_and_use_attention_fallback(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("quit-in-front-update-restart");
    let store = Store::open(&root).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("dirty.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        attention::testing::record(cx);
        attention::testing::set_refuse_front(true, cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let mut draft =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        draft.text = "Unsaved edit".into();
        edits.accept_sticky(draft).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
        register(&shared, cx);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| attention::testing::take_events(cx));

    // 1. Update-restart prompt under front refusal requests attention and focuses ConfirmClose.
    hooks::on("commit", || Err(std::io::ErrorKind::StorageFull.into()));
    gpui::TestAppContext::update(&view, |cx| begin_update_restart(|_, _| {}, cx));
    for _ in 0..10 {
        view.run_until_parked();
        write_queued(&writes, &checkpoints);
    }
    hooks::clear();

    assert!(questions(handle, &mut view).iter().any(|(_, asks)| *asks));
    assert!(confirm_close_focused(handle, &mut view));
    assert!(view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        refused_front(handle)
    );

    // Escape cancels update restart and cancels attention.
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(!view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );

    // 2. RestartHeld surfaces the front window / requests attention and clears on clear_update_restart.
    gpui::TestAppContext::update(&view, present_restart_held);
    view.run_until_parked();
    assert!(view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        refused_front(handle)
    );
    gpui::TestAppContext::update(&view, clear_update_restart);
    view.run_until_parked();
    assert!(!view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );

    // 3. Without front refusal, RestartHeld activates the background window directly.
    gpui::TestAppContext::update(&view, |cx| {
        attention::testing::set_refuse_front(false, cx);
    });
    gpui::TestAppContext::update(&view, present_restart_held);
    view.run_until_parked();
    assert!(is_active(&mut view));
    assert!(!view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        activated(handle)
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// Windows and Linux taskbar "Close window" / "Close all windows"
/// (`WorkspaceWindow::try_close`) uses the exact same owner: activates the
/// window, focuses `ConfirmClose`, re-presents on a second Close, preserves
/// prior discard answers across multiple unsaved tabs, explains blocked closes,
/// and re-presents a waiting Quit question.
#[gpui::test]
fn taskbar_close_window_activates_focuses_handles_second_close_blocked_and_quitting(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("quit-in-front-taskbar-close");
    let (handle, mut view) = unsaved_tabs(&root, cx);
    // unsaved_tabs has keep.pdf (active), a.pdf (dirty), b.pdf (clean), c.pdf (dirty).
    view.update(|_, cx| attention::testing::record(cx));
    view.deactivate_window();
    view.run_until_parked();

    // 1. First taskbar Close Window from background brings ConfirmClose to front with focus.
    assert!(!view.simulate_close());
    view.run_until_parked();
    assert_eq!(front_title(handle, &mut view), "a.pdf");
    assert!(is_active(&mut view));
    assert!(confirm_close_focused(handle, &mut view));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        activated(handle)
    );

    // 2. Second taskbar Close Window while ConfirmClose waits (from background) re-presents
    // the same question instead of being swallowed silently by Decision::Blocked.
    view.deactivate_window();
    view.run_until_parked();
    assert!(!view.simulate_close());
    view.run_until_parked();
    assert_eq!(front_title(handle, &mut view), "a.pdf");
    assert!(is_active(&mut view));
    assert!(confirm_close_focused(handle, &mut view));
    assert!(view.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .toasts()
            .read(cx)
            .item_for_test("close-blocked")
            .is_none()
    }));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        activated(handle)
    );

    // 3. Under front refusal, taskbar Close requests attention and Escape cancels it.
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| attention::testing::set_refuse_front(true, cx));
    assert!(!view.simulate_close());
    view.run_until_parked();
    assert!(view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        refused_front(handle)
    );
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(!view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );

    // 4. Taskbar Close while a Quit question is already waiting re-presents the Quit question.
    view.update(|_, cx| attention::testing::set_refuse_front(false, cx));
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| quit(cx));
    view.run_until_parked();
    assert!(view.read(is_quitting));
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| attention::testing::take_events(cx));

    assert!(!view.simulate_close());
    view.run_until_parked();
    assert!(is_active(&mut view));
    assert!(confirm_close_focused(handle, &mut view));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        activated(handle)
    );
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(!view.read(is_quitting));

    // 5. Blocked taskbar Close (busy editor on a.pdf while keep.pdf is active) switches to
    // a.pdf, shows close-blocked toast, and brings the window to front.
    handle
        .update(&mut view, |w, window, cx| {
            let tabs = w.agent_tabs().1;
            let keep = tabs[0].0.clone();
            tabs[1]
                .3
                .update(cx, |v, _| v.set_editor_busy_for_test(true));
            w.activate(&keep, window, cx);
        })
        .unwrap();
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| attention::testing::take_events(cx));

    assert!(!view.simulate_close());
    view.run_until_parked();
    assert_eq!(front_title(handle, &mut view), "a.pdf");
    assert!(is_active(&mut view));
    assert!(view.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .toasts()
            .read(cx)
            .item_for_test("close-blocked")
            .is_some()
    }));

    // 6. Unblock and discard both a.pdf and c.pdf in sequence: proves answers are preserved
    // across Decision::Prompted and attention cancels when closing finishes.
    handle
        .update(&mut view, |w, _, cx| {
            w.agent_tabs().1[1]
                .3
                .update(cx, |v, _| v.set_editor_busy_for_test(false));
        })
        .unwrap();
    view.update(|_, cx| attention::testing::set_refuse_front(true, cx));
    view.deactivate_window();
    view.run_until_parked();
    assert!(!view.simulate_close());
    view.run_until_parked();
    assert_eq!(front_title(handle, &mut view), "a.pdf");
    assert!(view.read(attention::testing::attention_active));

    // Discard a.pdf -> moves on to c.pdf (does not re-ask a.pdf).
    view.simulate_keystrokes("down down enter");
    view.run_until_parked();
    assert_eq!(front_title(handle, &mut view), "c.pdf");
    assert!(view.read(attention::testing::attention_active));

    // Discard c.pdf -> window closes cleanly and attention is cancelled.
    view.simulate_keystrokes("down down enter");
    view.run_until_parked();
    assert!(gpui::TestAppContext::read(&view, workspaces).is_empty());
    assert!(!gpui::TestAppContext::read(
        &view,
        attention::testing::attention_active
    ));

    std::fs::remove_dir_all(root).unwrap();
}

/// Two windows asking at once (taskbar "Close all windows") keep independent
/// per-window fallback timers and attention state: presenting B never replaces
/// A's pending fallback, activating B leaves A's pending fallback and active
/// attention alone, and answering in either order (B then A, or A then B)
/// cancels only the answered window while keeping shared attention (macOS Dock)
/// alive until the last waiting window finishes.
#[gpui::test]
fn two_windows_close_all_keeps_per_window_attention_in_both_answer_orders(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("quit-in-front-two-windows-close-all");
    cx.update(|cx| {
        let options = test_session(cx);
        attention::testing::record(cx);
        attention::testing::set_refuse_front(true, cx);
        attention::testing::set_defer_fallback(true, cx);
        let (_, dirty_a) = seed_dirty_for_restart(&root, "a.pdf", false, cx);
        let (_, dirty_b) = seed_dirty_for_restart(&root, "b.pdf", false, cx);
        window::open(options.clone(), vec![dirty_a], None, cx);
        window::open(options, vec![dirty_b], None, cx);
    });
    cx.run_until_parked();

    let windows = cx.read(workspaces);
    assert_eq!(windows.len(), 2);
    let (w1, w2) = (windows[0], windows[1]);
    let mut v1 = gpui::VisualTestContext::from_window(w1.window(), cx);
    let mut v2 = gpui::VisualTestContext::from_window(w2.window(), cx);
    let id1 = w1.window_id();
    let id2 = w2.window_id();

    // 1. Both windows present within the 250ms window: B does not replace A's
    // fallback, and activating B before fallbacks fire drops only B.
    v1.deactivate_window();
    v2.deactivate_window();
    v2.run_until_parked();
    assert!(!v1.simulate_close());
    assert!(!v2.simulate_close());
    v2.run_until_parked();

    let gen_a = v1
        .read(|cx| attention::testing::generation_for(id1, cx))
        .unwrap();
    let gen_b = v2
        .read(|cx| attention::testing::generation_for(id2, cx))
        .unwrap();
    assert_ne!(gen_a, gen_b);
    assert!(v1.read(|cx| attention::testing::has_pending_fallback(id1, cx)));
    assert!(v2.read(|cx| attention::testing::has_pending_fallback(id2, cx)));
    v2.update(|_, cx| {
        attention::testing::take_events(cx);
        attention::testing::take_cancelled_windows(cx);
    });

    // Activating B clears B's pending fallback and leaves A's pending fallback untouched.
    v2.update(|window, _| window.activate_window());
    v2.run_until_parked();
    assert!(!v2.read(|cx| attention::testing::has_pending_fallback(id2, cx)));
    assert!(v1.read(|cx| attention::testing::has_pending_fallback(id1, cx)));
    assert_eq!(
        v2.update(|_, cx| attention::testing::take_cancelled_windows(cx)),
        vec![id2]
    );

    // Firing both deferred fallbacks escalates only A; B's stale fallback is ignored.
    v1.update(|window, cx| attention::testing::fire_fallback(window, gen_a, cx));
    v2.update(|window, cx| attention::testing::fire_fallback(window, gen_b, cx));
    assert!(v1.read(|cx| attention::testing::attention_active_for(id1, cx)));
    assert!(!v2.read(|cx| attention::testing::attention_active_for(id2, cx)));
    assert!(v1.read(attention::testing::attention_active));
    assert_eq!(
        v1.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::RequestAttention(Some(id1))]
    );

    // Cancel both questions before Phase 2.
    v2.simulate_keystrokes("escape");
    v1.simulate_keystrokes("escape");
    v2.run_until_parked();
    assert!(!v1.read(attention::testing::attention_active));
    assert_eq!(
        v1.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );

    // 2. Both windows have active attention -> answer B first, then A.
    v1.update(|_, cx| attention::testing::set_defer_fallback(false, cx));
    v1.deactivate_window();
    v2.deactivate_window();
    v2.run_until_parked();
    assert!(!v1.simulate_close());
    assert!(!v2.simulate_close());
    v2.run_until_parked();
    assert!(v1.read(|cx| attention::testing::attention_active_for(id1, cx)));
    assert!(v2.read(|cx| attention::testing::attention_active_for(id2, cx)));
    v2.update(|_, cx| {
        attention::testing::take_events(cx);
        attention::testing::take_cancelled_windows(cx);
    });

    // Answering B cancels only B; A and shared (Dock) attention remain active.
    v2.simulate_keystrokes("escape");
    v2.run_until_parked();
    assert!(!v2.read(|cx| attention::testing::attention_active_for(id2, cx)));
    assert!(v1.read(|cx| attention::testing::attention_active_for(id1, cx)));
    assert!(v1.read(attention::testing::attention_active));
    assert_eq!(
        v2.update(|_, cx| attention::testing::take_cancelled_windows(cx)),
        vec![id2]
    );
    assert!(
        v2.update(|_, cx| attention::testing::take_events(cx))
            .is_empty()
    );
    assert!(
        questions(w1, &mut v1)
            .iter()
            .any(|(t, asks)| t == "a.pdf" && *asks)
    );

    // Answering A cancels A and ends shared attention now that no window remains.
    v1.simulate_keystrokes("escape");
    v1.run_until_parked();
    assert!(!v1.read(|cx| attention::testing::attention_active_for(id1, cx)));
    assert!(!v1.read(attention::testing::attention_active));
    assert_eq!(
        v1.update(|_, cx| attention::testing::take_cancelled_windows(cx)),
        vec![id1]
    );
    assert_eq!(
        v1.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );

    // 3. Activating B while both have active attention leaves A's attention intact.
    v1.deactivate_window();
    v2.deactivate_window();
    v2.run_until_parked();
    assert!(!v1.simulate_close());
    assert!(!v2.simulate_close());
    v2.run_until_parked();
    v2.update(|_, cx| {
        attention::testing::take_events(cx);
        attention::testing::take_cancelled_windows(cx);
    });

    v2.update(|window, _| window.activate_window());
    v2.run_until_parked();
    assert!(!v2.read(|cx| attention::testing::attention_active_for(id2, cx)));
    assert!(v1.read(|cx| attention::testing::attention_active_for(id1, cx)));
    assert!(v1.read(attention::testing::attention_active));
    assert_eq!(
        v2.update(|_, cx| attention::testing::take_cancelled_windows(cx)),
        vec![id2]
    );
    assert!(
        v2.update(|_, cx| attention::testing::take_events(cx))
            .is_empty()
    );

    // Re-arm B in the background so both windows are waiting again for the reverse order.
    v2.simulate_keystrokes("escape");
    v2.deactivate_window();
    v2.run_until_parked();
    assert!(!v2.simulate_close());
    v2.run_until_parked();
    assert!(v1.read(|cx| attention::testing::attention_active_for(id1, cx)));
    assert!(v2.read(|cx| attention::testing::attention_active_for(id2, cx)));
    v2.update(|_, cx| {
        attention::testing::take_events(cx);
        attention::testing::take_cancelled_windows(cx);
    });

    // 4. Reverse order: Discard A first, then Discard B.
    v1.simulate_keystrokes("down down enter");
    v2.run_until_parked();
    assert_eq!(gpui::TestAppContext::read(&v2, workspaces).len(), 1);
    assert!(!gpui::TestAppContext::read(&v2, |cx| {
        attention::testing::attention_active_for(id1, cx)
    }));
    assert!(gpui::TestAppContext::read(&v2, |cx| {
        attention::testing::attention_active_for(id2, cx)
    }));
    assert!(gpui::TestAppContext::read(
        &v2,
        attention::testing::attention_active
    ));
    assert_eq!(
        gpui::TestAppContext::update(&v2, attention::testing::take_cancelled_windows),
        vec![id1]
    );
    assert!(gpui::TestAppContext::update(&v2, attention::testing::take_events).is_empty());

    // Now Discard B: remaining window closes and shared attention ends.
    v2.simulate_keystrokes("down down enter");
    v2.run_until_parked();
    assert!(gpui::TestAppContext::read(&v2, workspaces).is_empty());
    assert!(!gpui::TestAppContext::read(
        &v2,
        attention::testing::attention_active
    ));
    assert_eq!(
        gpui::TestAppContext::update(&v2, attention::testing::take_cancelled_windows),
        vec![id2]
    );
    assert_eq!(
        gpui::TestAppContext::update(&v2, attention::testing::take_events),
        vec![AttentionEvent::CancelAttention]
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// A late attention fallback for an ended or superseded question generation is
/// dropped instead of requesting attention.
#[gpui::test]
fn late_fallback_for_ended_or_superseded_question_is_dropped(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("quit-in-front-late-fallback");
    cx.update(|cx| {
        let options = test_session(cx);
        attention::testing::record(cx);
        attention::testing::set_refuse_front(true, cx);
        attention::testing::set_defer_fallback(true, cx);
        let (_, dirty) = seed_dirty_for_restart(&root, "doc.pdf", false, cx);
        window::open(options, vec![dirty], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    let id = handle.window_id();

    // 1. Answered before fallback fires -> late fallback for generation 1 is dropped.
    view.deactivate_window();
    view.run_until_parked();
    assert!(!view.simulate_close());
    view.run_until_parked();
    let gen1 = view
        .read(|cx| attention::testing::generation_for(id, cx))
        .unwrap();
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    view.update(|_, cx| attention::testing::take_events(cx));

    view.update(|window, cx| attention::testing::fire_fallback(window, gen1, cx));
    assert!(!view.read(attention::testing::attention_active));
    assert!(
        view.update(|_, cx| attention::testing::take_events(cx))
            .is_empty()
    );

    // 2. Re-presenting supersedes generation 2 with generation 3: stale gen2 is
    // dropped, while live gen3 fires.
    assert!(!view.simulate_close());
    view.run_until_parked();
    let gen2 = view
        .read(|cx| attention::testing::generation_for(id, cx))
        .unwrap();
    assert!(!view.simulate_close());
    view.run_until_parked();
    let gen3 = view
        .read(|cx| attention::testing::generation_for(id, cx))
        .unwrap();
    assert_ne!(gen2, gen3);
    view.update(|_, cx| attention::testing::take_events(cx));

    view.update(|window, cx| attention::testing::fire_fallback(window, gen2, cx));
    assert!(!view.read(attention::testing::attention_active));
    assert!(
        view.update(|_, cx| attention::testing::take_events(cx))
            .is_empty()
    );

    view.update(|window, cx| attention::testing::fire_fallback(window, gen3, cx));
    assert!(view.read(|cx| attention::testing::attention_active_for(id, cx)));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::RequestAttention(Some(id))]
    );

    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(!view.read(attention::testing::attention_active));

    std::fs::remove_dir_all(root).unwrap();
}

/// Window A's waiting close question and attention survive an unrelated
/// cancelled update check in window B (and an unrelated cancelled Quit), while
/// clearing UpdateRestart clears only UpdateRestart entries.
#[gpui::test]
fn window_a_close_question_survives_cancelled_update_check_in_window_b(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("quit-in-front-reason-isolation");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        attention::testing::record(cx);
        attention::testing::set_refuse_front(true, cx);
        let (_, dirty_a) = seed_dirty_for_restart(&root, "a.pdf", false, cx);
        let clean_b = root.join("b.pdf");
        std::fs::write(&clean_b, b"%PDF-1.4\n").unwrap();
        let seed_b = Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(clean_b, page)));
        window::open(options.clone(), vec![dirty_a], None, cx);
        window::open(options, vec![seed_b], None, cx);
    });
    cx.run_until_parked();

    let windows = cx.read(workspaces);
    assert_eq!(windows.len(), 2);
    let (w1, w2) = (windows[0], windows[1]);
    let mut v1 = gpui::VisualTestContext::from_window(w1.window(), cx);
    let mut v2 = gpui::VisualTestContext::from_window(w2.window(), cx);
    let id1 = w1.window_id();
    let id2 = w2.window_id();

    // Window A has an active Close question behind another app.
    v1.deactivate_window();
    v2.deactivate_window();
    v2.run_until_parked();
    assert!(!v1.simulate_close());
    v1.run_until_parked();
    assert!(v1.read(|cx| attention::testing::attention_active_for(id1, cx)));
    v1.update(|_, cx| {
        attention::testing::take_events(cx);
        attention::testing::take_cancelled_windows(cx);
    });

    // Cancelling a mere update check in window B (`clear_update_restart`) and
    // cancelling an unrelated Quit must clear nothing on window A.
    gpui::TestAppContext::update(&v2, clear_update_restart);
    gpui::TestAppContext::update(&v2, cancel_quit);
    v2.run_until_parked();
    assert!(v1.read(|cx| attention::testing::attention_active_for(id1, cx)));
    assert!(v1.read(attention::testing::attention_active));
    assert!(
        v1.update(|_, cx| attention::testing::take_cancelled_windows(cx))
            .is_empty()
    );
    assert!(
        v1.update(|_, cx| attention::testing::take_events(cx))
            .is_empty()
    );
    assert!(
        questions(w1, &mut v1)
            .iter()
            .any(|(t, asks)| t == "a.pdf" && *asks)
    );

    // Even when window B holds an UpdateRestart notice, clearing UpdateRestart
    // cancels only window B and keeps window A's Close attention alive.
    gpui::TestAppContext::update(&v2, |cx| set_front(w2.window(), cx));
    gpui::TestAppContext::update(&v2, present_restart_held);
    v2.run_until_parked();
    assert!(v2.read(|cx| attention::testing::attention_active_for(id2, cx)));
    v2.update(|_, cx| {
        attention::testing::take_events(cx);
        attention::testing::take_cancelled_windows(cx);
    });

    gpui::TestAppContext::update(&v2, clear_update_restart);
    v2.run_until_parked();
    assert!(!v2.read(|cx| attention::testing::attention_active_for(id2, cx)));
    assert!(v1.read(|cx| attention::testing::attention_active_for(id1, cx)));
    assert!(v1.read(attention::testing::attention_active));
    assert_eq!(
        v2.update(|_, cx| attention::testing::take_cancelled_windows(cx)),
        vec![id2]
    );
    assert!(
        v2.update(|_, cx| attention::testing::take_events(cx))
            .is_empty()
    );

    // Answering window A cancels A and ends shared attention cleanly.
    v1.simulate_keystrokes("escape");
    v1.run_until_parked();
    assert!(!v1.read(|cx| attention::testing::attention_active_for(id1, cx)));
    assert!(!v1.read(attention::testing::attention_active));
    assert_eq!(
        v1.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// On Windows, local window activation without real system foreground
/// (`GetForegroundWindow() != hwnd`) must not cancel a pending fallback or an
/// active taskbar flash; only true foreground ends attention.
#[gpui::test]
fn locally_active_window_not_in_foreground_keeps_attention(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("quit-in-front-local-active-not-fg");
    cx.update(|cx| {
        let options = test_session(cx);
        attention::testing::record(cx);
        attention::testing::set_refuse_front(true, cx);
        attention::testing::set_defer_fallback(true, cx);
        let (_, dirty) = seed_dirty_for_restart(&root, "doc.pdf", false, cx);
        window::open(options, vec![dirty], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    let id = handle.window_id();

    // Window becomes locally active while another app holds foreground.
    view.deactivate_window();
    view.run_until_parked();
    view.update(|_, cx| attention::testing::set_not_foreground(id, true, cx));
    assert!(!view.simulate_close());
    view.run_until_parked();
    let generation = view
        .read(|cx| attention::testing::generation_for(id, cx))
        .unwrap();
    assert!(view.read(|cx| attention::testing::has_pending_fallback(id, cx)));
    view.update(|_, cx| {
        attention::testing::take_events(cx);
        attention::testing::take_cancelled_windows(cx);
    });

    // Local activation fires observe_window_activation, but must NOT cancel the fallback.
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    assert!(is_active(&mut view));
    assert!(view.read(|cx| attention::testing::has_pending_fallback(id, cx)));
    assert!(
        view.update(|_, cx| attention::testing::take_cancelled_windows(cx))
            .is_empty()
    );

    // Fallback fires while locally active but not foreground -> escalates to flash.
    view.update(|window, cx| attention::testing::fire_fallback(window, generation, cx));
    assert!(view.read(|cx| attention::testing::attention_active_for(id, cx)));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::RequestAttention(Some(id))]
    );

    // Another activation check while still behind another app keeps the flash alive.
    view.update(|window, cx| attention::window_activated(window, cx));
    assert!(view.read(|cx| attention::testing::attention_active_for(id, cx)));
    assert!(
        view.update(|_, cx| attention::testing::take_events(cx))
            .is_empty()
    );

    // Once the window genuinely reaches system foreground, attention clears.
    view.update(|window, cx| {
        attention::testing::set_not_foreground(id, false, cx);
        attention::window_activated(window, cx);
    });
    assert!(!view.read(|cx| attention::testing::attention_active_for(id, cx)));
    assert!(!view.read(attention::testing::attention_active));
    assert_eq!(
        view.update(|_, cx| attention::testing::take_events(cx)),
        vec![AttentionEvent::CancelAttention]
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// A long job that ends behind another program gives one quiet sign and brings no window to the
/// front. A short one, one the reader stopped, and one that ends in front give none.
#[gpui::test]
fn a_long_job_gives_one_sign_only_behind_another_program(cx: &mut gpui::TestAppContext) {
    use crate::ocr::{
        chooser::Pages,
        run::{Outline, Phase},
        session::{Outcome, Run, Status},
    };
    let (root, handle, mut view) = window_of("job-sign", &["book.pdf"], cx);
    view.update(|window, cx| {
        attention::testing::record(cx);
        window.activate_window();
    });
    view.run_until_parked();
    let document = handle
        .update(&mut view, |workspace, _, cx| {
            let viewer = workspace.active_viewer().unwrap();
            viewer.read(cx).shared().cloned().unwrap()
        })
        .unwrap();
    let ago = |seconds| std::time::Instant::now() - std::time::Duration::from_secs(seconds);
    let read = |view: &mut gpui::VisualTestContext, seconds, stop: bool| {
        document.update(view, |document, cx| {
            let pages = Pages::Ranges(vec![(1, 1)]);
            let mut run = Run::new(document.ocr.settings.clone(), pages, Default::default());
            Arc::get_mut(&mut run).unwrap().asked = ago(seconds);
            document.ocr.begin(run.clone());
            document.ocr.status = Status::Running(Phase::Processing { done: 1, total: 2 });
            if stop {
                document.ocr.stop();
            }
            let outline = Outline::default();
            document.finish_ocr(&run, Outcome::Applied { outline }, cx);
        });
        view.run_until_parked();
        view.update(|_, cx| attention::testing::take_events(cx))
    };
    let sign = vec![AttentionEvent::RequestAttention(Some(handle.window_id()))];

    assert!(is_active(&mut view));
    assert!(read(&mut view, 31, false).is_empty(), "in front");
    view.deactivate_window();
    view.run_until_parked();
    assert_eq!(read(&mut view, 31, false), sign);
    assert!(read(&mut view, 5, false).is_empty(), "short");
    assert!(read(&mut view, 31, true).is_empty(), "stopped");

    for stop in [false, true] {
        document.update(&mut view, |document, cx| {
            let options = document.scan.options.clone();
            let serial = document.scan.begin_run(vec![1], options).serial;
            document.scan.asked = Some(ago(31));
            if stop {
                document.stop_scan_run(cx);
            }
            let end = Err(crate::scan::review::RunEnd::Failed(
                "scanCleanup.errors.io",
                None,
            ));
            let source = gpui::WeakEntity::new_invalid();
            document.end_scan_run(serial, document.generation, end, false, source, cx);
        });
        let events = view.update(|_, cx| attention::testing::take_events(cx));
        assert_eq!(events, if stop { vec![] } else { sign.clone() });
    }
    assert!(!is_active(&mut view), "no window came to the front");
    let _ = std::fs::remove_dir_all(root);
}

/// Closing a tab, closing the window, or quitting while a print job is in
/// `FinishingPrint` keeps the tab and window alive, surfaces the printing tab's
/// visible "Finishing" toast without stacking a duplicate busy toast or Stop
/// prompt, and lets Quit succeed once finishing completes.
#[gpui::test]
fn quit_blocked_by_finishing_print_activates_tab_without_stacking_busy_toast(
    cx: &mut gpui::TestAppContext,
) {
    let (root, handle, mut view) = window_of(
        "quit-in-front-finishing-print",
        &["front.pdf", "print.pdf"],
        cx,
    );
    let (front_id, print_id, print_viewer) = handle
        .update(&mut view, |w, window, cx| {
            let tabs = w.agent_tabs().1;
            let front_id = tabs[0].0.clone();
            let print_id = tabs[1].0.clone();
            let print_viewer = tabs[1].3.clone();
            print_viewer.update(cx, |v, _| v.set_finishing_print_for_test(true));
            w.activate(&front_id, window, cx);
            (front_id, print_id, print_viewer)
        })
        .unwrap();

    // Closing the printing tab keeps it alive without opening ConfirmClose.
    handle
        .update(&mut view, |w, window, cx| {
            w.close_tab(&print_id, window, cx)
        })
        .unwrap();
    view.run_until_parked();
    assert_eq!(
        handle
            .update(&mut view, |w, _, _| w.agent_tabs().1.len())
            .unwrap(),
        2
    );
    assert_eq!(view.read(|cx| print_viewer.read(cx).dialog_kind()), None);

    // Closing the window or quitting activates print.pdf and keeps the window open
    // without stacking a duplicate "Document is busy" toast over "Finishing".
    assert!(!view.simulate_close());
    view.run_until_parked();
    assert_eq!(front_title(handle, &mut view), "print.pdf");
    assert_eq!(view.read(|cx| print_viewer.read(cx).dialog_kind()), None);
    assert!(view.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .toasts()
            .read(cx)
            .item_for_test("close-blocked")
            .is_none()
    }));

    handle
        .update(&mut view, |w, window, cx| w.activate(&front_id, window, cx))
        .unwrap();
    view.update(|_, cx| quit(cx));
    view.run_until_parked();
    assert!(!view.read(is_quitting));
    assert_eq!(front_title(handle, &mut view), "print.pdf");
    assert_eq!(view.read(|cx| print_viewer.read(cx).dialog_kind()), None);
    assert!(view.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .toasts()
            .read(cx)
            .item_for_test("close-blocked")
            .is_none()
    }));

    // Once finishing ends, Quit closes cleanly.
    view.update(|_, cx| print_viewer.update(cx, |v, _| v.set_finishing_print_for_test(false)));
    view.update(|_, cx| quit(cx));
    view.run_until_parked();
    assert!(gpui::TestAppContext::read(&view, workspaces).is_empty());

    let _ = std::fs::remove_dir_all(root);
}
