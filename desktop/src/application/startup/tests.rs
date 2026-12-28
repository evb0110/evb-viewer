use super::*;
use crate::{
    application::{Instance, handle_activation, pending},
    assistant::runtime::Assistant,
    shell::settings::{PreferenceEdit, Settings},
    workspace::session,
};
use futures::{FutureExt, executor::block_on};

#[gpui::test]
fn a_forwarded_file_stays_pending_through_quit_and_handover(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("waiting.pdf");
    fs::write(&path, b"%PDF-1.4\n").unwrap();
    let (tx, mut rx) = mpsc::unbounded();
    let _owner = Instance::claim(dir.path(), &[], false, tx.clone())
        .unwrap()
        .unwrap();
    cx.update(session::tests::test_session);
    let task = cx.update(|cx| {
        cx.set_global(Checking::new(false, tx.clone(), None));
        open(cx)
    });
    cx.run_until_parked();
    let shell = block_on(task).unwrap();
    cx.update(|cx| cx.global_mut::<Checking>().shell = Some(shell));
    assert!(
        Instance::claim(dir.path(), std::slice::from_ref(&path), false, tx.clone())
            .unwrap()
            .is_none()
    );
    let mut view = gpui::VisualTestContext::from_window(shell.into(), cx);
    view.simulate_accessibility_activation();
    cx.update(session::quit);
    let ready = cx.spawn(async move |mut cx| {
        decided(&mut cx).await;
        cx.update(|cx| {
            assert!(!cx.global::<Checking>().quit);
            assert!(handle_activation(rx.try_recv().unwrap(), cx));
            assert!(rx.try_recv().is_err());
        });
        rx
    });
    view.run_until_parked();
    view.update(|window, cx| {
        window.draw(cx).clear(cx);
        let question = cx
            .global::<Settings>()
            .active
            .strings
            .text("errors.runtime.quitWaitingDescription");
        assert!(
            crate::ui::a11y_nodes(window)
                .values()
                .any(|node| node["aria"]["label"] == question)
        );
        assert_eq!(pending(cx), 0);
    });
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    let mut rx = ready.now_or_never().expect("Quit was cancelled");
    assert_eq!(cx.read(pending), 1);
    assert!(!tx.is_closed());
    let later = dir.path().join("later.pdf");
    fs::write(&later, b"%PDF-1.4\n").unwrap();
    assert!(
        Instance::claim(dir.path(), std::slice::from_ref(&later), false, tx)
            .unwrap()
            .is_none()
    );
    cx.update(|cx| {
        assert!(handle_activation(rx.try_recv().unwrap(), cx));
        assert_eq!(crate::application::queued_for_test(cx), [path, later]);
    });
    assert!(rx.try_recv().is_err());
}

#[gpui::test]
fn failed_start_has_no_live_writer_or_assistant(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    fs::write(&file, br#"{"version":2,"authorName":"First"}"#).unwrap();
    let (tx, _rx) = mpsc::unbounded();
    let task = cx.update(|cx| {
        crate::field::install(cx);
        cx.set_global(Checking::new(true, tx, Some(dir.path().to_owned())));
        open(cx)
    });
    cx.run_until_parked();
    let _window = block_on(task).unwrap();
    let (failed, _) = prepare::<()>(Some(dir.path()), |_| Err(io::ErrorKind::StorageFull.into()));
    assert!(failed.is_err());
    fs::write(&file, br#"{"version":2,"authorName":"Successor"}"#).unwrap();
    cx.update(|cx| {
        assert!(!cx.has_global::<Assistant>());
        assert!(!cx.has_global::<session::Session>());
        Settings::set_preference(PreferenceEdit::AuthorName("Stale".into()), cx);
        Settings::flush(cx);
    });
    cx.run_until_parked();
    assert_eq!(
        Settings::load(Some(dir.path())).active.author_name,
        "Successor"
    );
}

#[gpui::test]
fn initial_files_get_a_choice_and_accepted_quit_refuses_further_deliveries(
    cx: &mut gpui::TestAppContext,
) {
    let (tx, _rx) = mpsc::unbounded();
    let task = cx.update(|cx| {
        crate::field::install(cx);
        cx.set_global(Checking::new(true, tx.clone(), None));
        open(cx)
    });
    cx.run_until_parked();
    let shell = block_on(task).unwrap();
    cx.update(|cx| cx.global_mut::<Checking>().shell = Some(shell));
    let mut view = gpui::VisualTestContext::from_window(shell.into(), cx);
    view.simulate_accessibility_activation();
    cx.update(session::quit);
    view.run_until_parked();
    assert!(!tx.is_closed());
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(!tx.is_closed());
    cx.update(session::quit);
    view.run_until_parked();
    view.update(|window, cx| {
        window.draw(cx).clear(cx);
        let question = cx
            .global::<Settings>()
            .active
            .strings
            .text("errors.runtime.quitWaitingDescription");
        assert!(
            crate::ui::a11y_nodes(window)
                .values()
                .any(|node| node["aria"]["label"] == question)
        );
        answer_quit(true, cx);
    });
    assert!(
        tx.unbounded_send(Activation::Open(vec!["later.pdf".into()]))
            .is_err()
    );
    view.run_until_parked();
    view.update(|window, cx| {
        window.draw(cx).clear(cx);
        let waiting = cx
            .global::<Settings>()
            .active
            .strings
            .text("errors.runtime.stoppingStartup");
        assert!(
            crate::ui::a11y_nodes(window)
                .values()
                .any(|node| node["aria"]["label"] == waiting)
        );
    });
}

#[test]
fn a_stalled_store_gets_only_a_bounded_head_start() {
    use std::{sync::mpsc, time::Instant};
    let (release, gate) = mpsc::channel();
    let (done, result) = mpsc::channel();
    let start = Instant::now();
    start_worker(move || {
        let _ = done.send(gate.recv_timeout(Duration::from_secs(2)));
    })
    .unwrap();
    assert!(start.elapsed() >= Duration::from_millis(50));
    assert_eq!(result.try_recv(), Err(mpsc::TryRecvError::Empty));
    release.send(42).unwrap();
    assert_eq!(result.recv().unwrap(), Ok(42));
}
