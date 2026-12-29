//! Real local sockets, the foreground queue and a real Combine page.
use super::{handoff::*, *};
use crate::workspace::session;
use futures::{
    Future, Stream,
    channel::{mpsc, oneshot},
};
use std::{
    pin::Pin,
    task::{Context, Poll, Wake, Waker},
};

struct ThreadWaker(thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

fn receive(
    rx: &mut mpsc::UnboundedReceiver<Activation>,
    mut ended: Option<&mut oneshot::Receiver<String>>,
) -> handoff::Request {
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let deadline = ended.is_none().then(|| Instant::now() + COMBINE_TIMEOUT);
    loop {
        if let Some(done) = ended.as_deref_mut()
            && let Poll::Ready(result) = Pin::new(done).poll(&mut cx)
        {
            match result {
                Ok(error) => panic!("handover sender ended before request arrived: {error}"),
                Err(_) => panic!("handover sender panicked before request arrived"),
            }
        }
        match Pin::new(&mut *rx).poll_next(&mut cx) {
            Poll::Ready(Some(Activation::Handoff(request))) => return request,
            Poll::Ready(_) => panic!("missing handover"),
            Poll::Pending => {}
        }
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for handover");
            thread::park_timeout(left);
        } else {
            thread::park();
        }
    }
}

fn send_and_admit<T: Send + std::fmt::Debug>(
    cx: &mut gpui::TestAppContext,
    rx: &mut mpsc::UnboundedReceiver<Activation>,
    send: impl FnOnce() -> T + Send,
) -> T {
    let (done, mut ended) = oneshot::channel();
    thread::scope(|scope| {
        let sent = scope.spawn(move || {
            let result = send();
            let _ = done.send(format!("{result:?}"));
            result
        });
        let request = receive(rx, Some(&mut ended));
        let _ = cx.update(|cx| request.admit(cx));
        sent.join().unwrap()
    })
}

#[gpui::test]
fn an_admitted_retry_needs_neither_the_share_nor_another_window_turn(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path();
    let (tx, mut rx) = mpsc::unbounded();
    let instance = Instance::claim(profile, &[], false, tx).unwrap().unwrap();
    instance.startup(true).unwrap().confirm();
    let id = fs::read_to_string(profile.join("native-instance")).unwrap();
    let peer = probe(&id).unwrap().owner;
    let options = cx.update(session::tests::test_session);
    cx.spawn(async move |mut cx| session::start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    let picture = profile.join("share.jpg");
    fs::write(&picture, "picture").unwrap();
    let batch = Batch::new(std::slice::from_ref(&picture), true);
    let first = peer.submit(&batch, COMBINE_TIMEOUT).unwrap();
    let pending = receive(&mut rx, None);
    let _second = peer.submit(&batch, COMBINE_TIMEOUT).unwrap();
    let racing = receive(&mut rx, None);
    drop(first);
    assert_eq!(cx.update(|cx| pending.admit(cx)), Ok(()));
    fs::remove_file(picture).unwrap();
    // Do not service another activation. The success must be available
    // even if the foreground is busy and the original file has gone.
    assert_eq!(peer.send(&batch, COMBINE_TIMEOUT).unwrap(), Ok(()));
    assert_eq!(cx.update(|cx| racing.admit(cx)), Ok(()));
    cx.read(|cx| {
        let tabs = session::front(cx).unwrap().read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].3.read(cx).combine_names_for_test(), ["share.jpg"]);
    });
}

#[gpui::test]
fn next_waits_for_admission_and_retries_the_same_batch(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path();
    let receipt = profile.join("native-usable");
    let (tx, mut rx) = mpsc::unbounded();
    let instance = Instance::claim(profile, &[], false, tx).unwrap().unwrap();
    let id = fs::read_to_string(profile.join("native-instance")).unwrap();
    let cold = probe(&id).unwrap();
    assert_eq!(cold.phase, Phase::Starting);
    let peer = cold.owner;
    assert!(peer.confirm(profile).is_err());
    let options = cx.update(session::tests::test_session);
    let picture = profile.join("a #1.jpg");
    fs::write(&picture, "picture").unwrap();
    let missing = Batch::new(std::slice::from_ref(&picture), true);
    instance.startup(true).unwrap().confirm();
    assert_eq!(probe(&id).unwrap().phase, Phase::Ready);
    assert!(!receipt.exists());
    let mut wrong = peer.clone();
    wrong.version.push_str(".1");
    assert!(wrong.confirm(profile).is_err());
    assert_eq!(
        wrong.send(&missing, COMBINE_TIMEOUT).unwrap(),
        Err(Refusal::Unavailable)
    );
    assert!(!receipt.exists());
    let confirm = |cx: &mut gpui::TestAppContext, rx: &mut mpsc::UnboundedReceiver<Activation>| {
        send_and_admit(cx, rx, || peer.confirm(profile))
    };
    assert!(confirm(cx, &mut rx).is_err());
    assert!(!receipt.exists());
    let deliver = |batch: &Batch,
                   cx: &mut gpui::TestAppContext,
                   rx: &mut mpsc::UnboundedReceiver<Activation>| {
        send_and_admit(cx, rx, || peer.send(batch, COMBINE_TIMEOUT)).unwrap()
    };
    assert_eq!(deliver(&missing, cx, &mut rx), Err(Refusal::Window));
    let lost = peer.submit(&missing, COMBINE_TIMEOUT).unwrap();
    let refused = receive(&mut rx, None);
    drop(lost);
    assert_eq!(cx.update(|cx| refused.admit(cx)), Err(Refusal::Window));
    cx.spawn(async move |mut cx| session::start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    fs::create_dir(&receipt).unwrap();
    assert!(confirm(cx, &mut rx).is_err());
    fs::remove_dir(&receipt).unwrap();
    confirm(cx, &mut rx).unwrap();
    assert_eq!(
        fs::read_to_string(&receipt).unwrap(),
        format!("{id} {}", peer.version)
    );
    let mixed = Batch::new(&[picture.clone(), profile.join("missing.pdf")], true);
    assert_eq!(deliver(&mixed, cx, &mut rx), Err(Refusal::Invalid));
    let full = Batch::new(&vec![picture.clone(); MAX_FILES + 1], false);
    assert_eq!(deliver(&full, cx, &mut rx), Err(Refusal::Limit));
    let files: Vec<_> = (0..MAX_FILES)
        .map(|i| profile.join(format!("{i}.pdf")))
        .collect();
    assert_eq!(deliver(&Batch::new(&files, false), cx, &mut rx), Ok(()));
    assert_eq!(
        deliver(
            &Batch::new(std::slice::from_ref(&picture), false),
            cx,
            &mut rx
        ),
        Err(Refusal::Limit)
    );
    assert_eq!(cx.read(crate::application::pending), MAX_FILES);

    // Leave a timed-out request pending on the real activation channel.
    let late = peer
        .submit(
            &Batch::new(std::slice::from_ref(&picture), true),
            Duration::ZERO,
        )
        .unwrap();
    drop(late);
    let expired = receive(&mut rx, None);
    assert_eq!(cx.update(|cx| expired.admit(cx)), Err(Refusal::Expired));
    let lost = peer.submit(&missing, COMBINE_TIMEOUT).unwrap();
    let pending = receive(&mut rx, None);
    drop(lost);
    assert_eq!(cx.update(|cx| pending.admit(cx)), Ok(()));
    assert_eq!(peer.send(&missing, COMBINE_TIMEOUT).unwrap(), Ok(()));
    cx.run_until_parked();
    cx.read(|cx| {
        let lists: Vec<_> = session::front(cx)
            .unwrap()
            .read(cx)
            .unwrap()
            .agent_tabs()
            .1
            .into_iter()
            .map(|(_, _, _, viewer)| viewer.read(cx).combine_names_for_test())
            .collect();
        assert_eq!(lists, [["a #1.jpg"]]);
    });

    fs::remove_file(&receipt).unwrap();
    let closing = Batch::new(&[picture], true);
    let _socket = peer.submit(&closing, COMBINE_TIMEOUT).unwrap();
    let request = receive(&mut rx, None);
    cx.update(|cx| {
        session::quit(cx);
        assert_eq!(request.admit(cx), Err(Refusal::Closing));
    });
    assert!(confirm(cx, &mut rx).is_err());
    assert!(!receipt.exists());
}

#[test]
fn a_postponed_import_never_gets_a_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path();
    let (tx, _rx) = mpsc::unbounded();
    let instance = Instance::claim(profile, &[], false, tx).unwrap().unwrap();
    let id = fs::read_to_string(profile.join("native-instance")).unwrap();
    instance.startup(false).unwrap().confirm();
    let status = probe(&id).unwrap();
    assert_eq!(status.phase, Phase::Postponed);
    assert!(status.owner.confirm(profile).is_err());
    assert!(!profile.join("native-usable").exists());
}

#[gpui::test]
fn system_exit_refuses_new_batches_but_replays_success(cx: &mut gpui::TestAppContext) {
    // The shutdown owner is process-wide. Keep its irreversible exit in a child.
    const CHILD: &str = "EVB_TEST_HANDOVER_EXIT";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "application::instance::paired::system_exit_refuses_new_batches_but_replays_success"])
            .env(CHILD, "1")
            .output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path();
    let (tx, mut rx) = mpsc::unbounded();
    let instance = Instance::claim(profile, &[], false, tx).unwrap().unwrap();
    instance.startup(true).unwrap().confirm();
    let id = fs::read_to_string(profile.join("native-instance")).unwrap();
    let peer = probe(&id).unwrap().owner;
    let options = cx.update(session::tests::test_session);
    cx.spawn(async move |mut cx| session::start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    let picture = profile.join("photo.jpg");
    fs::write(&picture, "picture").unwrap();
    let admitted = Batch::new(std::slice::from_ref(&picture), true);
    let fresh = Batch::new(&[picture], true);
    let _first = peer.submit(&admitted, COMBINE_TIMEOUT).unwrap();
    let request = receive(&mut rx, None);
    assert_eq!(cx.update(|cx| request.admit(cx)), Ok(()));
    let _new = peer.submit(&fresh, COMBINE_TIMEOUT).unwrap();
    let request = receive(&mut rx, None);
    let resume = crate::application::shutdown::test_support::pause_system_exit();
    assert_eq!(cx.update(|cx| request.admit(cx)), Err(Refusal::Closing));
    assert_eq!(peer.send(&admitted, COMBINE_TIMEOUT).unwrap(), Ok(()));
    cx.read(|cx| {
        let tabs = session::front(cx).unwrap().read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].3.read(cx).combine_names_for_test(), ["photo.jpg"]);
    });
    resume.send(()).unwrap();
}
