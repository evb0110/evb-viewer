use super::*;
use crate::application::update::{self, Command, Origin, StateSummary, test_support};
use evb_desktop::updates::Event;
use evb_updater::{APP_VERSION, Refusal, ReleaseTag};
use gpui::{Modifiers, px, size};

fn reader_win(
    dir: &Path,
    nightly: bool,
    state: StateSummary,
    cx: &mut gpui::TestAppContext,
) -> (WorkspaceHandle, gpui::VisualTestContext) {
    cx.update(|cx| {
        let opt = test_session(cx);
        cx.set_global(Settings::load(Some(dir)));
        test_support::install_mock(state, cx);
        test_support::native_build(nightly, cx);
        window::open(opt, vec![], None, cx);
    });
    cx.run_until_parked();
    let h = cx.read(|cx| workspaces(cx)[0]);
    let v = gpui::VisualTestContext::from_window(h.window(), cx);
    v.simulate_resize(size(px(1200.), px(3000.)));
    v.run_until_parked();
    (h, v)
}

fn settings_win(
    dir: &Path,
    nightly: bool,
    state: StateSummary,
    cx: &mut gpui::TestAppContext,
) -> (WorkspaceHandle, gpui::VisualTestContext) {
    let (h, mut v) = reader_win(dir, nightly, state, cx);
    let _ = h.update(&mut v, |w, win, cx| {
        let t = w.active_viewer().cloned().unwrap();
        t.update(cx, |v, cx| v.open_settings_page(win, cx));
    });
    v.run_until_parked();
    (h, v)
}

fn toasts(h: WorkspaceHandle, cx: &App) -> usize {
    h.read(cx).unwrap().toasts().read(cx).dismissible_count()
}

fn send(ev: Event, origin: Origin, inst: bool, v: &gpui::VisualTestContext) {
    let s = StateSummary::Idle;
    v.cx.update(|cx| test_support::simulate_event(ev, s, origin, false, inst, false, cx));
    v.run_until_parked();
}

#[gpui::test]
fn turning_nightly_switch_off_shows_no_check_line_or_notice(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let ready = StateSummary::Ready {
        version: "0.2.3-nightly.20261229.1".into(),
    };
    let (h, mut v) = settings_win(dir.path(), true, ready, cx);
    let sw = v.debug_bounds("settings-get-nightly").unwrap();
    v.simulate_click(sw.center(), Modifiers::default());
    v.run_until_parked();
    assert!(v.debug_bounds("settings-updates-install").is_none());
    v.read(|cx| {
        assert_eq!(
            (toasts(h, cx), update::nightly_choice(cx)),
            (0, Some(false))
        );
        assert!(!Command::Install.enabled(cx));
        assert!(update::panel_status(cx).is_none());
    });
    let up = Event::UpToDate(ReleaseTag::parse_version(APP_VERSION));
    send(up, Origin::Auto, false, &v);
    v.read(|cx| assert_eq!(toasts(h, cx), 0));
}

#[gpui::test]
fn install_failure_stays_in_status_until_opened_and_keeps_details(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, v) = settings_win(dir.path(), false, StateSummary::Idle, cx);
    let err = Event::Refused(Refusal::Unavailable("offline".into()));
    send(err, Origin::Manual, false, &v);
    v.read(|cx| {
        assert_eq!(toasts(h, cx), 0);
        assert!(update::panel_status(cx).unwrap().error);
    });
    send(
        Event::InstallFailed("installer exited 2".into()),
        Origin::Manual,
        true,
        &v,
    );
    v.cx.update(|cx| {
        assert_eq!(toasts(h, cx), 0);
        assert_eq!(
            update::status_presentation(cx).unwrap().tone,
            update::StatusTone::Warning
        );
        update::viewed(cx);
        assert!(update::status_presentation(cx).unwrap().idle);
        assert!(
            update::panel_status(cx)
                .unwrap()
                .detail
                .unwrap()
                .contains("installer exited 2")
        );
    });
}

#[gpui::test]
fn clicking_the_version_checks_in_place(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, mut v) = reader_win(dir.path(), false, StateSummary::Idle, cx);
    let status = |cx: &App| update::status_presentation(cx).unwrap();
    let idle = v.read(status);
    let button = v.debug_bounds("status-update").unwrap();
    v.simulate_click(button.center(), Modifiers::default());
    v.run_until_parked();
    v.read(|cx| {
        let strings = &cx.global::<Settings>().active.strings;
        assert_eq!(idle.tooltip, strings.text("settings.checkForUpdates"));
        assert_eq!(status(cx).label, strings.text("updates.checkingStatus"));
        assert_eq!(status(cx).action, None);
        assert_eq!(h.read(cx).unwrap().agent_tabs().1.len(), 1);
    });
    send(
        Event::UpToDate(ReleaseTag::parse_version(APP_VERSION)),
        Origin::Manual,
        false,
        &v,
    );
    v.read(|cx| {
        assert_eq!(
            status(cx).label,
            cx.global::<Settings>()
                .active
                .strings
                .text("updates.upToDateTitle")
        );
        assert_eq!(status(cx).action, idle.action);
    });
    v.cx.executor()
        .advance_clock(std::time::Duration::from_secs(4));
    v.run_until_parked();
    assert_eq!(v.read(status), idle);
}

#[gpui::test]
fn automatic_offer_waits_for_a_page_and_remembers_the_version(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, mut v) = reader_win(dir.path(), false, StateSummary::Idle, cx);
    v.update(|window, cx| {
        window.activate_window();
        test_support::install_mock(StateSummary::Idle, cx);
    });
    let event = |event, state, v: &gpui::VisualTestContext| {
        v.cx.update(|cx| {
            test_support::simulate_event(event, state, Origin::Auto, false, false, false, cx);
        });
        v.run_until_parked();
    };
    let ready = |version: &str| StateSummary::Ready {
        version: version.into(),
    };
    let available = |version: &str| StateSummary::Available {
        version: version.into(),
    };
    let bounds = |v: &mut gpui::VisualTestContext| v.debug_bounds("toast-update-offer");
    event(Event::Ready, ready("0.2.5"), &v);
    assert!(bounds(&mut v).is_none());
    v.cx.update(update::page_ready);
    v.run_until_parked();
    let card = bounds(&mut v).unwrap();
    v.deactivate_window();
    v.cx.update(|cx| cx.refresh_windows());
    v.run_until_parked();
    assert_eq!(bounds(&mut v), Some(card));
    v.update(|window, _| window.activate_window());
    v.run_until_parked();
    assert_eq!(bounds(&mut v), Some(card));
    event(
        Event::Refused(Refusal::Unavailable("offline".into())),
        ready("0.2.5"),
        &v,
    );
    assert_eq!(bounds(&mut v), Some(card));
    v.cx.executor()
        .advance_clock(std::time::Duration::from_secs(60));
    event(Event::Ready, ready("0.2.6"), &v);
    assert_eq!(bounds(&mut v), Some(card));
    v.read(|cx| {
        let host = h.read(cx).unwrap().toasts();
        assert!(
            host.read(cx)
                .item_for_test("update-offer")
                .unwrap()
                .title
                .contains("0.2.6")
        );
    });
    event(Event::Available, available("0.2.7"), &v);
    assert!(bounds(&mut v).is_none());
    event(Event::Ready, ready("0.2.7"), &v);
    let later = v.debug_bounds("toast-action-update-later").unwrap();
    v.simulate_click(later.center(), Modifiers::default());
    v.run_until_parked();
    assert!(bounds(&mut v).is_none());
    assert!(v.read(|cx| Command::Install.enabled(cx)));
    event(Event::Ready, ready("0.2.7"), &v);
    assert!(bounds(&mut v).is_none());
    v.cx.update(|cx| {
        cx.set_global(Settings::load(Some(dir.path())));
        test_support::install_mock(StateSummary::Idle, cx);
        update::page_ready(cx);
    });
    event(Event::Ready, ready("0.2.7"), &v);
    assert!(bounds(&mut v).is_none());
    event(Event::Available, available("0.2.8"), &v);
    event(Event::Ready, ready("0.2.8"), &v);
    assert_eq!(bounds(&mut v), Some(card));
}

#[gpui::test]
fn only_automatic_unskipped_offers_can_restart_from_the_notice(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut v) = reader_win(dir.path(), false, StateSummary::Idle, cx);
    v.update(|window, cx| {
        window.activate_window();
        update::page_ready(cx);
    });
    for (origin, skipped) in [
        (Origin::Manual, false),
        (Origin::Auto, true),
        (Origin::Auto, false),
    ] {
        v.cx.update(|cx| {
            let ready = StateSummary::Ready {
                version: "0.2.6".into(),
            };
            test_support::simulate_event(Event::Ready, ready, origin, true, false, skipped, cx);
        });
        v.run_until_parked();
        let button = v.debug_bounds("toast-action-update-accept");
        assert_eq!(button.is_some(), origin == Origin::Auto && !skipped);
        if let Some(button) = button {
            v.simulate_click(button.center(), Modifiers::default());
            v.run_until_parked();
            assert_eq!(v.read(test_support::performed), [Command::Install]);
            assert!(v.debug_bounds("toast-update-offer").is_none());
        }
    }
}

#[gpui::test]
fn quiet_restart_waits_for_the_reader_and_preserves_activation(cx: &mut gpui::TestAppContext) {
    use crate::ocr::{run::Phase, session::Status};
    let root = tempfile::tempdir().unwrap();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let panel = crate::shell::settings::PreferenceEdit::AssistantPanelEnabled(true);
        Settings::set_preference(panel, cx);
        crate::assistant::runtime::install_with(Some(root.path().into()), true, vec![], cx);
        crate::application::present_for_test(cx);
        cx.global_mut::<Session>().settled = true;
        let (shared, seed) = seed_dirty_for_restart(root.path(), "note.pdf", false, cx);
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    let (handle, mut view) = first_window(cx);
    let viewer = first_viewer(handle, cx);
    let ready = |version: &str, cx: &mut gpui::TestAppContext| {
        cx.update(|cx| {
            test_support::install_mock(StateSummary::Idle, cx);
            test_support::idle(300., "0.2.5", cx);
            update::page_ready(cx);
            let state = StateSummary::Ready {
                version: version.into(),
            };
            test_support::simulate_event(Event::Ready, state, Origin::Auto, true, false, false, cx);
        });
        cx.run_until_parked();
    };
    let minute = |cx: &mut gpui::TestAppContext| {
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
        cx.read(test_support::performed)
    };
    ready("0.2.6", cx);
    assert!(view.debug_bounds("toast-update-offer").is_none());
    assert!(minute(cx).is_empty());
    shared.update(cx, |doc, _| assert!(doc.edits.as_mut().unwrap().undo()));
    assert!(!cx.read(unsaved));
    assert!(minute(cx).is_empty(), "Redo lives in memory");
    shared.update(cx, |doc, _| {
        doc.edits = None;
        doc.ocr.status = Status::Running(Phase::Preparing);
    });
    assert!(minute(cx).is_empty());
    shared.update(cx, |doc, _| doc.ocr.status = Status::Idle);
    cx.update(|cx| test_support::idle(299., "0.2.5", cx));
    assert!(minute(cx).is_empty());
    ready("0.2.5", cx);
    assert!(minute(cx).is_empty());
    for background in [false, true] {
        ready("0.2.6", cx);
        view.update(|window, _| window.activate_window());
        if background {
            view.deactivate_window();
        }
        assert_eq!(minute(cx), [Command::Install]);
        assert_eq!(cx.read(test_support::background), Some(background));
    }
    // What only memory holds keeps the app running, and the quiet time starts when it is gone.
    type Hold = fn(&Viewer, bool, &mut App);
    let holds: [(&str, Hold); 2] = [
        ("a protected PDF", |viewer, on, cx| {
            (viewer.shared().unwrap().clone()).update(cx, |doc, _| doc.protected = on);
        }),
        ("a conversation", |viewer, on, cx| {
            use crate::assistant::{chat, providers::Driver, runtime};
            let window = workspaces(cx)[0];
            let tab = window
                .read(cx)
                .unwrap()
                .owned_tabs()
                .next()
                .unwrap()
                .0
                .clone();
            let key = chat::Key {
                instance: "codex".into(),
                owner: chat::DocumentTab::of(tab, viewer, cx),
            };
            let chats = runtime::chats(cx).unwrap();
            let chat = chats.open_for_test(&key, Driver::Codex);
            chat.messages.clear();
            if on {
                (chat.messages).push(chat::Message::for_test(
                    chat::Role::Assistant,
                    "Answer",
                    None,
                    Some(1),
                ));
            }
        }),
    ];
    for (name, hold) in holds {
        ready("0.2.6", cx);
        let set = |on, cx: &mut gpui::TestAppContext| {
            view.cx
                .update(|cx| viewer.update(cx, |v, cx| hold(v, on, cx)));
            cx.run_until_parked();
        };
        set(true, cx);
        assert!(minute(cx).is_empty(), "{name}");
        set(false, cx);
        for _ in 0..4 {
            assert!(minute(cx).is_empty(), "{name}: too early");
        }
        assert_eq!(minute(cx), [Command::Install], "{name}");
    }
    let query = view
        .update(|window, cx| viewer.update(cx, |v, cx| v.open_search_field_for_test(window, cx)));
    ready("0.2.6", cx);
    view.update(|window, cx| query.update(cx, |f, cx| f.set_text("word", window, cx)));
    assert!(minute(cx).is_empty(), "a typed search");
    ready("0.2.6", cx);
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.show_password_for_test(root.path().join("locked.pdf"), false, window, cx);
        })
    });
    assert!(minute(cx).is_empty());
}
