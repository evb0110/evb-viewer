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
fn a_ready_update_restarts_by_itself_or_says_what_it_waits_for(cx: &mut gpui::TestAppContext) {
    use crate::assistant::{chat, providers::Driver, runtime};
    use crate::ocr::{run::Phase, session::Status};
    let root = tempfile::tempdir().unwrap();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let panel = crate::shell::settings::PreferenceEdit::AssistantPanelEnabled(true);
        Settings::set_preference(panel, cx);
        runtime::install_with(Some(root.path().into()), true, vec![], cx);
        crate::application::present_for_test(cx);
        cx.global_mut::<Session>().settled = true;
        let (shared, seed) = seed_dirty_for_restart(root.path(), "note.pdf", false, cx);
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    let (handle, mut view) = first_window(cx);
    let viewer = first_viewer(handle, cx);
    view.simulate_resize(size(px(1200.), px(900.)));
    view.run_until_parked();
    view.update(|window, _| window.activate_window());
    // A finished chat comes back, so it holds nothing.
    cx.update(|cx| {
        let tab = handle.read(cx).unwrap().agent_tabs().0.unwrap().clone();
        let owner = chat::DocumentTab::of(tab, viewer.read(cx), cx);
        let instance = "codex".to_owned();
        let chats = runtime::chats(cx).unwrap();
        let chat = chats.open_for_test(&chat::Key { instance, owner }, Driver::Codex);
        let answer = chat::Message::for_test(chat::Role::Assistant, "Answer", None, Some(1));
        chat.messages.push(answer);
    });
    let scroll = |view: &mut gpui::VisualTestContext| {
        view.simulate_event(gpui::ScrollEvent {
            position: gpui::point(px(200.), px(200.)),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., -3.)),
            ..Default::default()
        });
        view.run_until_parked();
    };
    let ready = |version: &str, origin, cx: &mut gpui::TestAppContext| {
        cx.update(|cx| {
            test_support::install_mock(StateSummary::Idle, cx);
            test_support::unattended("0.2.5", cx);
            update::page_ready(cx);
            let state = StateSummary::Ready {
                version: version.into(),
            };
            test_support::simulate_event(Event::Ready, state, origin, true, false, false, cx);
        });
        cx.run_until_parked();
    };
    let step = |duration: Duration, cx: &mut gpui::TestAppContext| {
        cx.executor().advance_clock(duration);
        cx.run_until_parked();
        cx.read(test_support::performed)
    };
    let tick = |cx: &mut gpui::TestAppContext| step(Duration::from_secs(1), cx);
    let notice = |cx: &mut gpui::TestAppContext| {
        cx.read(|cx| {
            let host = handle.read(cx).unwrap().toasts();
            let item = host.read(cx).item_for_test("update-offer")?;
            Some(item.description.clone().unwrap_or_default())
        })
    };
    let status_says = |key: &'static str, cx: &mut gpui::TestAppContext| {
        cx.read(|cx| {
            let strings = &cx.global::<Settings>().active.strings;
            let expected = strings.text(key);
            let status = update::status_presentation(cx).expect("status presentation");
            assert_eq!(status.label, expected, "status label {key}");
            assert_eq!(status.tooltip, expected, "status tooltip {key}");
            assert_ne!(
                status.label,
                strings.text("updates.restartStatus"),
                "status must name what it waits for ({key})"
            );
        });
    };
    let says = |key: &'static str, cx: &mut gpui::TestAppContext| {
        let text = cx.read(|cx| cx.global::<Settings>().active.strings.text(key).to_owned());
        assert_eq!(notice(cx).as_deref(), Some(text.as_str()), "{key}");
        status_says(key, cx);
    };

    scroll(&mut view);
    ready("0.2.6", Origin::Auto, cx);
    says("updates.waitsForSave", cx);
    assert!(step(Duration::from_secs(900), cx).is_empty());
    // The steps of Undo merely stand there: they hold nothing.
    shared.update(cx, |doc, _| assert!(doc.edits.as_mut().unwrap().undo()));
    assert!(!cx.read(unsaved));
    scroll(&mut view);
    assert!(tick(cx).is_empty(), "the reader is still at it");
    status_says("updates.waitsForPause", cx);
    assert!(tick(cx).is_empty(), "the reader is still at it");
    assert!(
        step(Duration::from_millis(900), cx).is_empty(),
        "the reader is still at it"
    );
    assert_eq!(step(Duration::from_millis(100), cx), [Command::Install]);
    shared.update(cx, |doc, _| doc.edits = None);

    // A search holds for a minute after its last letter, whatever else the reader does meanwhile.
    for front in [true, false] {
        view.update(|window, _| window.activate_window());
        scroll(&mut view);
        ready("0.2.6", Origin::Auto, cx);
        view.update(|window, cx| {
            viewer.update(cx, |v, cx| v.open_search_field_for_test(window, cx));
            window.draw(cx).clear(cx);
        });
        view.simulate_input("lease");
        for _ in 0..3 {
            assert!(tick(cx).is_empty());
        }
        says("updates.waitsForPause", cx);
        if front {
            assert!(step(Duration::from_secs(50), cx).is_empty());
            scroll(&mut view);
            assert!(tick(cx).is_empty());
            assert!(step(Duration::from_secs(5), cx).is_empty());
            assert_eq!(tick(cx), [Command::Install], "in front: true");
        } else {
            scroll(&mut view);
            view.deactivate_window();
            assert_eq!(tick(cx), [Command::Install], "in front: false");
        }
    }
    // The last letter above is a minute ago now. Text that the app puts into the field is not typing.
    cx.executor().advance_clock(Duration::from_secs(60));
    view.update(|window, cx| {
        window.activate_window();
        let field = viewer.update(cx, |v, cx| v.open_search_field_for_test(window, cx));
        field.update(cx, |f, cx| f.set_text("rent", window, cx));
    });
    scroll(&mut view);
    ready("0.2.6", Origin::Auto, cx);
    assert!(tick(cx).is_empty());
    assert!(tick(cx).is_empty());
    assert_eq!(tick(cx), [Command::Install]);

    // An open protected PDF would ask for its password again.
    shared.update(cx, |doc, _| doc.protected = true);
    for front in [true, false] {
        view.update(|window, _| window.activate_window());
        scroll(&mut view);
        ready("0.2.6", Origin::Auto, cx);
        assert!(step(Duration::from_secs(59), cx).is_empty());
        says("updates.waitsForPause", cx);
        if !front {
            scroll(&mut view);
            view.deactivate_window();
        }
        assert_eq!(tick(cx), [Command::Install], "protected, in front: {front}");
    }
    shared.update(cx, |doc, _| doc.protected = false);

    for origin in [Origin::Auto, Origin::Manual] {
        for background in [false, true] {
            view.update(|window, _| window.activate_window());
            scroll(&mut view);
            if background {
                view.deactivate_window();
            }
            ready("0.2.6", origin, cx);
            if origin == Origin::Auto && !background {
                assert!(cx.read(test_support::performed).is_empty());
                assert!(tick(cx).is_empty(), "the reader is still at it");
                assert!(tick(cx).is_empty(), "the reader is still at it");
                assert!(
                    step(Duration::from_millis(900), cx).is_empty(),
                    "the reader is still at it"
                );
                assert!(notice(cx).is_none());
                status_says("updates.waitsForPause", cx);
                assert_eq!(
                    step(Duration::from_millis(100), cx),
                    [Command::Install],
                    "{origin:?}"
                );
            } else {
                assert_eq!(
                    cx.read(test_support::performed),
                    [Command::Install],
                    "{origin:?} background={background} restarts at once"
                );
            }
            assert_eq!(cx.update(test_support::background), Some(background));
            view.update(|window, _| window.activate_window());
            cx.run_until_parked();
            let back = cx.update(test_support::background);
            assert_eq!(back, Some(false), "the reader came back before the handoff");
        }
    }
    view.update(|window, _| window.activate_window());
    cx.executor().advance_clock(Duration::from_secs(5));
    ready("0.2.5", Origin::Auto, cx);
    assert!(
        step(Duration::from_secs(5), cx).is_empty(),
        "this version was tried before"
    );
    assert_eq!(
        cx.read(|cx| update::status_presentation(cx).unwrap().label),
        cx.read(|cx| {
            cx.global::<Settings>()
                .active
                .strings
                .text("updates.restartStatus")
                .to_owned()
        })
    );
    cx.update(|cx| update::perform(Command::Install, cx));
    assert_eq!(
        cx.read(test_support::performed),
        [Command::Install],
        "only by a click"
    );

    // No answer at the last check before the restart: the same wait goes on. A version that failed
    // in any other way is not tried again by itself.
    let ended = |event: Event, cx: &mut gpui::TestAppContext| {
        cx.update(|cx| {
            let state = StateSummary::Ready {
                version: "0.2.6".into(),
            };
            test_support::simulate_event(event, state, Origin::Auto, false, true, false, cx);
        });
        cx.run_until_parked();
    };
    cx.executor().advance_clock(Duration::from_secs(5));
    ready("0.2.6", Origin::Auto, cx);
    assert_eq!(cx.read(test_support::performed), [Command::Install]);
    ended(Event::Refused(Refusal::Unavailable("offline".into())), cx);
    for _ in 0..299 {
        assert_eq!(tick(cx).len(), 1, "not at once");
    }
    assert_eq!(tick(cx), [Command::Install; 2]);
    ended(Event::InstallFailed("no".into()), cx);
    assert_eq!(step(Duration::from_secs(400), cx), [Command::Install; 2]);

    // A restart that could not keep everything says why until it is tried again a minute later.
    cx.executor().advance_clock(Duration::from_secs(5));
    ready("0.2.6", Origin::Auto, cx);
    assert_eq!(cx.read(test_support::performed), [Command::Install]);
    cx.update(|cx| {
        let version = "0.2.6".into();
        test_support::set_state(StateSummary::Ready { version }, cx);
        test_support::hold("updates.waitsForSave", cx);
    });
    cx.run_until_parked();
    for _ in 0..59 {
        assert_eq!(tick(cx).len(), 1, "not at once");
        says("updates.waitsForSave", cx);
    }
    assert_eq!(tick(cx), [Command::Install; 2]);

    let working = |on, cx: &mut gpui::TestAppContext| {
        shared.update(cx, |doc, _| {
            doc.ocr.status = if on {
                Status::Running(Phase::Preparing)
            } else {
                Status::Idle
            };
        });
    };
    working(true, cx);
    ready("0.2.6", Origin::Manual, cx);
    says("updates.waitsForWork", cx);
    assert!(step(Duration::from_secs(900), cx).is_empty());
    scroll(&mut view);
    working(false, cx);
    assert_eq!(tick(cx), [Command::Install]);

    // Full screen may be a presentation, which goes on behind another window or app.
    view.update(|window, _| window.toggle_fullscreen());
    ready("0.2.6", Origin::Auto, cx);
    says("updates.waitsForFullscreen", cx);
    assert!(step(Duration::from_secs(900), cx).is_empty());
    cx.update(|cx| {
        let options = cx.global::<Session>().options.clone();
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let other = cx
        .read(workspaces)
        .into_iter()
        .find(|w| *w != handle)
        .unwrap();
    other
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    assert!(step(Duration::from_secs(900), cx).is_empty());
    other
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    view.deactivate_window();
    cx.run_until_parked();
    assert!(step(Duration::from_secs(900), cx).is_empty());
    view.update(|window, _| window.toggle_fullscreen());
    assert_eq!(tick(cx), [Command::Install]);
    view.update(|window, _| window.activate_window());

    // Later keeps the notice away, not the restart.
    shared.update(cx, |doc, _| doc.protected = true);
    scroll(&mut view);
    ready("0.2.6", Origin::Auto, cx);
    says("updates.waitsForPause", cx);
    let later = view.debug_bounds("toast-action-update-later").unwrap();
    view.simulate_click(later.center(), Modifiers::default());
    view.run_until_parked();
    assert!(tick(cx).is_empty());
    assert!(notice(cx).is_none());
    status_says("updates.waitsForPause", cx);
    // A newer version says it again, at once.
    cx.update(|cx| {
        let state = StateSummary::Ready {
            version: "0.2.7".into(),
        };
        test_support::simulate_event(Event::Ready, state, Origin::Auto, true, false, false, cx);
    });
    cx.run_until_parked();
    says("updates.waitsForPause", cx);
    shared.update(cx, |doc, _| doc.protected = false);
    assert!(tick(cx).is_empty());
    assert_eq!(tick(cx), [Command::Install]);

    // A restart that somebody clicked: what comes after it is not the next quiet moment.
    let perform = |command, cx: &mut gpui::TestAppContext| {
        cx.update(|cx| update::perform(command, cx));
        cx.run_until_parked();
    };
    let arrives = |version: &str, cx: &mut gpui::TestAppContext| {
        let version = version.into();
        cx.update(|cx| {
            let state = StateSummary::Ready { version };
            test_support::simulate_event(Event::Ready, state, Origin::Auto, true, false, false, cx);
        });
        cx.run_until_parked();
    };
    // Cancel is meant for this version, also if it is offered again. A newer one restarts.
    scroll(&mut view);
    ready("0.2.6", Origin::Auto, cx);
    perform(Command::Install, cx);
    perform(Command::Cancel, cx);
    arrives("0.2.6", cx);
    let cancelled = [Command::Install, Command::Cancel];
    assert_eq!(step(Duration::from_secs(400), cx), cancelled);
    assert!(cx.read(|cx| Command::Install.enabled(cx)), "a click works");
    arrives("0.2.7", cx);
    assert_eq!(cx.read(test_support::performed).len(), 3);
    // A file that is opened meanwhile only puts it off.
    scroll(&mut view);
    ready("0.2.6", Origin::Auto, cx);
    perform(Command::Install, cx);
    cx.update(update::interrupt_install);
    cx.run_until_parked();
    for _ in 0..299 {
        assert_eq!(tick(cx), cancelled, "not at once");
    }
    assert_eq!(tick(cx).len(), 3);
    // It could not keep everything.
    scroll(&mut view);
    ready("0.2.6", Origin::Auto, cx);
    perform(Command::Install, cx);
    cx.update(|cx| {
        let (version, key) = ("0.2.6".into(), "updates.restartHeldDescription");
        test_support::set_state(StateSummary::Held { version, key }, cx);
        test_support::hold(key, cx);
    });
    cx.run_until_parked();
    for _ in 0..59 {
        assert_eq!(tick(cx).len(), 1, "not at once");
        status_says("updates.restartHeldDescription", cx);
    }
    assert_eq!(tick(cx), [Command::Install; 2]);
    // The offer is withdrawn.
    scroll(&mut view);
    ready("0.2.6", Origin::Auto, cx);
    assert!(cx.read(test_support::waits));
    cx.update(|cx| {
        let none = Event::UpToDate(ReleaseTag::parse_version(APP_VERSION));
        test_support::simulate_event(
            none,
            StateSummary::Idle,
            Origin::Auto,
            false,
            false,
            false,
            cx,
        );
    });
    assert!(!cx.read(test_support::waits));

    scroll(&mut view);
    ready("0.2.6", Origin::Auto, cx);
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.show_password_for_test(root.path().join("locked.pdf"), false, window, cx);
        })
    });
    assert!(step(Duration::from_secs(5), cx).is_empty());
    says("updates.waitsForDialog", cx);
}

#[gpui::test]
fn pointer_movement_never_holds_update_restart_but_in_app_input_and_menus_do(
    cx: &mut gpui::TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        crate::application::present_for_test(cx);
        cx.global_mut::<Session>().settled = true;
        let (_, seed) = seed_dirty_for_restart(root.path(), "note.pdf", false, cx);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let (handle, mut view) = first_window(cx);
    let viewer = first_viewer(handle, cx);
    let shared = view.read(|cx| viewer.read(cx).shared().cloned().unwrap());
    shared.update(cx, |doc, _| doc.edits = None);
    view.simulate_resize(size(px(1200.), px(900.)));
    view.run_until_parked();
    view.update(|window, _| window.activate_window());

    let scroll = |target: &mut gpui::VisualTestContext| {
        target.simulate_event(gpui::ScrollEvent {
            position: gpui::point(px(200.), px(200.)),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., -3.)),
            ..Default::default()
        });
        target.run_until_parked();
    };
    let ready = |version: &str, origin, cx: &mut gpui::TestAppContext| {
        cx.update(|cx| {
            test_support::install_mock(StateSummary::Idle, cx);
            test_support::unattended("0.2.5", cx);
            update::page_ready(cx);
            let state = StateSummary::Ready {
                version: version.into(),
            };
            test_support::simulate_event(Event::Ready, state, origin, true, false, false, cx);
        });
        cx.run_until_parked();
    };
    let step = |duration: Duration, cx: &mut gpui::TestAppContext| {
        cx.executor().advance_clock(duration);
        cx.run_until_parked();
        cx.read(test_support::performed)
    };
    let tick = |cx: &mut gpui::TestAppContext| step(Duration::from_secs(1), cx);
    let status_says = |key: &'static str, cx: &mut gpui::TestAppContext| {
        cx.read(|cx| {
            let strings = &cx.global::<Settings>().active.strings;
            let expected = strings.text(key);
            let status = update::status_presentation(cx).expect("status presentation");
            assert_eq!(status.label, expected, "status label {key}");
            assert_eq!(status.tooltip, expected, "status tooltip {key}");
            assert_ne!(status.label, strings.text("updates.restartStatus"));
        });
    };

    // 1. Moving the pointer continuously never resets in-app input or delays restart.
    scroll(&mut view);
    ready("0.2.6", Origin::Auto, cx);
    for i in 1u8..=5 {
        let p = gpui::point(px(120. + f32::from(i) * 40.), px(160. + f32::from(i) * 25.));
        view.simulate_mouse_move(p, None, Modifiers::none());
        assert!(
            step(Duration::from_millis(500), cx).is_empty(),
            "waiting at step {i}"
        );
        status_says("updates.waitsForPause", cx);
    }
    assert_eq!(
        cx.read(since_input),
        Duration::from_millis(2500),
        "pointer moves must never reset since_input"
    );
    view.simulate_mouse_move(gpui::point(px(480.), px(320.)), None, Modifiers::none());
    assert!(step(Duration::from_millis(400), cx).is_empty());
    view.simulate_mouse_move(gpui::point(px(520.), px(340.)), None, Modifiers::none());
    assert_eq!(
        step(Duration::from_millis(100), cx),
        [Command::Install],
        "continuous pointer motion must still restart at 3 s"
    );

    // 2. When no in-app input happened recently, moving the pointer restarts at once on Ready.
    cx.executor().advance_clock(Duration::from_secs(10));
    view.simulate_mouse_move(gpui::point(px(300.), px(220.)), None, Modifiers::none());
    ready("0.2.6", Origin::Auto, cx);
    assert_eq!(cx.read(test_support::performed), [Command::Install]);

    // 3. Scrolling in the app waits 3 s after the LAST scroll.
    scroll(&mut view);
    ready("0.2.6", Origin::Auto, cx);
    assert!(tick(cx).is_empty());
    assert!(tick(cx).is_empty());
    scroll(&mut view);
    assert!(tick(cx).is_empty(), "1 s after second scroll");
    assert!(tick(cx).is_empty(), "2 s after second scroll");
    assert!(
        step(Duration::from_millis(900), cx).is_empty(),
        "2.9 s after second scroll"
    );
    status_says("updates.waitsForPause", cx);
    assert_eq!(
        step(Duration::from_millis(100), cx),
        [Command::Install],
        "restarts 3 s after the last scroll"
    );

    // 4. Pinching in the app also counts as in-app input.
    view.simulate_event(gpui::PinchEvent {
        position: gpui::point(px(300.), px(300.)),
        delta: 0.1,
        phase: gpui::TouchPhase::Moved,
        ..Default::default()
    });
    view.run_until_parked();
    ready("0.2.6", Origin::Auto, cx);
    assert!(tick(cx).is_empty());
    assert!(tick(cx).is_empty());
    assert_eq!(tick(cx), [Command::Install]);

    // 5. Across multiple windows, the newest in-app input in any window counts.
    cx.update(|cx| {
        let options = cx.global::<Session>().options.clone();
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let other = cx
        .read(workspaces)
        .into_iter()
        .find(|w| *w != handle)
        .unwrap();
    let mut other_view = gpui::VisualTestContext::from_window(other.window(), cx);
    other_view.simulate_resize(size(px(1200.), px(900.)));
    other_view.run_until_parked();
    view.update(|window, _| window.activate_window());
    scroll(&mut view);
    ready("0.2.6", Origin::Auto, cx);
    assert!(tick(cx).is_empty());
    assert!(tick(cx).is_empty());
    scroll(&mut other_view);
    view.simulate_mouse_move(gpui::point(px(260.), px(260.)), None, Modifiers::none());
    assert!(tick(cx).is_empty(), "1 s after second-window scroll");
    assert!(tick(cx).is_empty(), "2 s after second-window scroll");
    assert_eq!(
        tick(cx),
        [Command::Install],
        "restarts 3 s after second-window input"
    );
    other
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();

    // 6. An open menu holds restart and names it in both notice and status bar; closing lets it go.
    view.update(|window, _| window.activate_window());
    cx.executor().advance_clock(Duration::from_secs(5));
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.app_menu_from(gpui::Bounds::default(), window, cx)
        });
    });
    settle_and_draw(&mut view);
    assert!(
        view.update(|window, cx| crate::ui::WindowOverlays::menu_open(window, cx)),
        "menu must be open"
    );
    ready("0.2.6", Origin::Auto, cx);
    assert!(step(Duration::from_secs(10), cx).is_empty());
    status_says("updates.waitsForDialog", cx);
    let expected = cx.read(|cx| {
        cx.global::<Settings>()
            .active
            .strings
            .text("updates.waitsForDialog")
            .to_owned()
    });
    let description = cx.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .toasts()
            .read(cx)
            .item_for_test("update-offer")
            .and_then(|item| item.description.clone())
    });
    assert_eq!(description.as_deref(), Some(expected.as_str()));
    view.simulate_keystrokes("escape");
    settle_and_draw(&mut view);
    assert!(
        !view.update(|window, cx| crate::ui::WindowOverlays::menu_open(window, cx)),
        "Escape must close menu"
    );
    assert!(tick(cx).is_empty(), "Escape counts as a keystroke (1 s)");
    assert!(tick(cx).is_empty(), "Escape counts as a keystroke (2 s)");
    assert_eq!(tick(cx), [Command::Install]);

    // 7. App not in front restarts at once even right after in-app input.
    view.update(|window, _| window.activate_window());
    scroll(&mut view);
    view.deactivate_window();
    ready("0.2.6", Origin::Auto, cx);
    assert_eq!(cx.read(test_support::performed), [Command::Install]);

    // 8. A manual check restarts at once even right after in-app input.
    view.update(|window, _| window.activate_window());
    scroll(&mut view);
    ready("0.2.6", Origin::Manual, cx);
    assert_eq!(cx.read(test_support::performed), [Command::Install]);
}

#[gpui::test]
fn finished_hidden_optimize_waits_for_save_copy_before_update_restart(
    cx: &mut gpui::TestAppContext,
) {
    use crate::workspace::close::{Confirmations, Decision, Scope};
    let (dir, handle, mut view) = window_of("optimize-quiet-restart", &["book.pdf"], cx);
    let source = dir.join("book.pdf");
    let copy_one = dir.join("candidate-1.pdf");
    let copy_two = dir.join("candidate-2.pdf");
    let saved = dir.join("book-optimized.pdf");
    let missing_dir_target = dir.join("missing-dir").join("book-optimized.pdf");
    std::fs::copy(&source, &copy_one).unwrap();
    std::fs::copy(&source, &copy_two).unwrap();
    let viewer = view.read(|cx| handle.read(cx).unwrap().active_viewer().unwrap().clone());
    view.update(|window, cx| {
        window.activate_window();
        crate::application::present_for_test(cx);
        let session = cx.global_mut::<Session>();
        session.settled = true;
        session.store = Some(crate::store::Store::open(&dir.join("profile")).unwrap());
    });
    view.simulate_resize(size(px(1200.), px(900.)));
    view.run_until_parked();
    let ready = |version: &str, view: &mut gpui::VisualTestContext| {
        view.update(|_, cx| {
            test_support::install_mock(StateSummary::Idle, cx);
            test_support::unattended("0.2.5", cx);
            update::page_ready(cx);
            let state = StateSummary::Ready {
                version: version.into(),
            };
            test_support::simulate_event(Event::Ready, state, Origin::Auto, true, false, false, cx);
        });
        view.run_until_parked();
    };
    let step = |duration: Duration, view: &mut gpui::VisualTestContext| {
        view.executor().advance_clock(duration);
        view.run_until_parked();
        view.read(test_support::performed)
    };
    let tick = |view: &mut gpui::VisualTestContext| step(Duration::from_secs(1), view);
    let says = |key: &'static str, view: &mut gpui::VisualTestContext| {
        view.read(|cx| {
            let expected = cx.global::<Settings>().active.strings.text(key);
            let host = handle.read(cx).unwrap().toasts();
            let item = host
                .read(cx)
                .item_for_test("update-offer")
                .expect("update-offer toast");
            assert_eq!(item.description.as_deref(), Some(expected), "{key}");
            let status = update::status_presentation(cx).expect("status presentation");
            assert_eq!(status.label, expected, "status {key}");
            assert_eq!(status.tooltip, expected, "status tooltip {key}");
        });
    };

    // 1. Finish Optimize while hidden behind its toast: restart, move, and sleep must wait,
    //    and manual close prompts before discarding it (Cancel keeps it parked).
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.finish_hidden_optimize_for_test(copy_one, window, cx);
            assert!(v.snapshot(cx).is_none(), "move must not drop Ready copy");
            assert!(
                v.is_eviction_protected(cx),
                "sleep must not drop Ready copy"
            );
            assert_eq!(
                v.may_close(Scope::Tab, false, &Confirmations::default(), window, cx),
                Decision::Prompted,
                "manual close must ask before discarding a finished copy"
            );
            assert_eq!(v.dialog_kind(), Some("confirm-close"));
        });
    });
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    ready("0.2.6", &mut view);
    says("updates.waitsForOptimize", &mut view);
    assert!(step(Duration::from_secs(900), &mut view).is_empty());

    // 2. Explicit discard (reopen from Optimize toast + Escape) releases the hold.
    let details = view
        .debug_bounds("toast-action-optimize-details")
        .expect("optimize details toast action");
    view.simulate_click(details.center(), Modifiers::default());
    view.run_until_parked();
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(tick(&mut view).is_empty());
    assert!(tick(&mut view).is_empty());
    assert_eq!(tick(&mut view), [Command::Install]);

    // 3. Finish hidden Optimize again; Save Copy cancellation and failure keep it protected.
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.finish_hidden_optimize_for_test(copy_two, window, cx);
        });
    });
    ready("0.2.7", &mut view);
    says("updates.waitsForOptimize", &mut view);
    assert!(step(Duration::from_secs(900), &mut view).is_empty());
    let details = view
        .debug_bounds("toast-action-optimize-details")
        .expect("optimize details toast action");
    view.simulate_click(details.center(), Modifiers::default());
    view.run_until_parked();
    view.update(|_, cx| {
        viewer.update(cx, |v, cx| v.trigger_optimize_save_copy_for_test(cx));
    });
    view.simulate_new_path_selection(|_| None);
    view.run_until_parked();
    assert!(step(Duration::from_secs(900), &mut view).is_empty());

    view.update(|_, cx| {
        viewer.update(cx, |v, cx| v.trigger_optimize_save_copy_for_test(cx));
    });
    view.simulate_new_path_selection(|_| Some(missing_dir_target.clone()));
    view.run_until_parked();
    assert!(step(Duration::from_secs(900), &mut view).is_empty());

    // 4. Save Copy succeeds: file is on disk and automatic restart is now allowed.
    view.update(|_, cx| {
        viewer.update(cx, |v, cx| v.trigger_optimize_save_copy_for_test(cx));
    });
    view.simulate_new_path_selection(|_| Some(saved.clone()));
    view.run_until_parked();
    assert_eq!(
        std::fs::read(&saved).unwrap(),
        std::fs::read(&source).unwrap()
    );
    assert_eq!(tick(&mut view), [Command::Install]);

    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn close_quit_and_restart_ask_for_optimize_copy_and_numbering_table(cx: &mut gpui::TestAppContext) {
    use crate::workspace::close::{Changes, Confirmations, Decision, Job, JobKind, Scope};
    let root = crate::store::testing::scratch("order-c-close-table");
    let open_clean = |tag: &str, cx: &mut gpui::TestAppContext| {
        let dir = root.join(tag);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("book.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let copy = dir.join("candidate.pdf");
        std::fs::copy(&path, &copy).unwrap();
        cx.update(|cx| {
            let opt = test_session(cx);
            let opened = cx.global::<Session>().readers.inert_pdf_catalog(
                path.clone(),
                PAGE,
                serde_json::json!({}),
            );
            window::open(opt, vec![Seed::opened(Ok(opened))], None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx).last().copied().unwrap());
        let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
        let viewer = view.read(|cx| handle.read(cx).unwrap().active_viewer().unwrap().clone());
        view.update(|window, cx| {
            window.activate_window();
            crate::application::present_for_test(cx);
            let session = cx.global_mut::<Session>();
            session.settled = true;
            session.writer = None;
            // Seed page labels on open (matching a real PDF metadata read) so later
            // Number Pages input does not bump `edits.generation()` after Optimize finishes.
            viewer.update(cx, |v, cx| v.seed_labels_for_test(cx));
        });
        view.run_until_parked();
        (dir, copy, handle, view, viewer)
    };

    #[derive(Clone, Copy)]
    enum Case {
        Optimize,
        Numbering,
        Both,
        BothDirty,
    }
    let scopes = [Scope::Tab, Scope::Window, Scope::Quit, Scope::UpdateRestart];
    let cases = [Case::Optimize, Case::Numbering, Case::Both, Case::BothDirty];
    for (si, scope) in scopes.into_iter().enumerate() {
        for (ci, case) in cases.into_iter().enumerate() {
            let tag = format!("s{si}-c{ci}");
            let (_, copy, handle, mut view, viewer) = open_clean(&tag, cx);
            let has_opt = !matches!(case, Case::Numbering);
            let has_num = !matches!(case, Case::Optimize);
            let has_dirty = matches!(case, Case::BothDirty);
            let visible_opt = matches!(case, Case::Optimize) && scope == Scope::Tab;
            view.update(|window, cx| {
                viewer.update(cx, |v, cx| {
                    if has_opt {
                        v.finish_optimize_for_test(copy.clone(), visible_opt, window, cx);
                    }
                    if has_num {
                        v.enter_unapplied_numbering_for_test("A-", window, cx);
                    }
                    if has_dirty {
                        // An unsaved sticky note makes the tab dirty without invalidating the PDF revision.
                        let note =
                            crate::pilot_edit::NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400")
                                .unwrap();
                        v.restore_note_for_test(note, cx);
                        v.type_note_for_test("draft", cx);
                    }
                });
            });
            view.run_until_parked();

            // Trigger the close / quit / clicked restart (on App, outside window update).
            let restart_ready = std::rc::Rc::new(std::cell::Cell::new(None));
            let trigger = |ready: &std::rc::Rc<std::cell::Cell<Option<bool>>>,
                           view: &mut gpui::VisualTestContext| {
                match scope {
                    Scope::Tab => {
                        let tab_id = view.read(|cx| {
                            handle
                                .read(cx)
                                .unwrap()
                                .owned_tabs()
                                .next()
                                .unwrap()
                                .0
                                .clone()
                        });
                        view.cx.update(|cx| {
                            let _ =
                                handle.update(cx, |w, window, cx| w.close_tab(&tab_id, window, cx));
                        });
                    }
                    Scope::Window => {
                        view.cx.update(|cx| {
                            let _ = handle.update(cx, |_, window, cx| {
                                window.dispatch_action(
                                    Box::new(crate::shell::commands::CloseWindow),
                                    cx,
                                );
                            });
                        });
                    }
                    Scope::Quit => view.cx.update(quit),
                    Scope::UpdateRestart => {
                        let ready = ready.clone();
                        view.cx.update(|cx| {
                            test_support::install_mock(StateSummary::Idle, cx);
                            test_support::set_check_origin(Origin::Manual, cx);
                            begin_update_restart(move |res, _| ready.set(Some(res.is_ok())), cx);
                        });
                    }
                }
                view.run_until_parked();
            };

            trigger(&restart_ready, &mut view);
            let (title, body, rows) = view.read(|cx| {
                assert_eq!(
                    viewer.read(cx).dialog_kind(),
                    Some("confirm-close"),
                    "{tag}"
                );
                viewer
                    .read(cx)
                    .confirm_close_copy_for_test(cx)
                    .expect("confirm-close copy")
            });
            view.read(|cx| {
                let s = &cx.global::<Settings>().active.strings;
                let expected_title = match scope {
                    Scope::Tab => s.text("tabs.confirmCloseDirtyTitle"),
                    Scope::Window | Scope::Quit | Scope::UpdateRestart => {
                        s.text("tabs.confirmCloseWindowDirtyTitle")
                    }
                };
                assert_eq!(title, expected_title, "{tag}: title");
                let opt_line = s
                    .text("tabs.closeDiscardsOptimize")
                    .replace("{name}", "\u{2068}book.pdf\u{2069}");
                let num_line = s.text("tabs.closeDiscardsNumbering");
                assert_eq!(
                    body.contains(&opt_line),
                    has_opt,
                    "{tag}: opt sentence in {body:?}"
                );
                assert_eq!(
                    body.contains(num_line),
                    has_num,
                    "{tag}: num sentence in {body:?}"
                );
                if has_dirty {
                    assert_eq!(rows.len(), 3, "{tag}: Cancel / Save changes / Discard");
                    assert_eq!(rows[1], s.text("status.saveChanges"), "{tag}");
                } else {
                    assert_eq!(rows.len(), 2, "{tag}: Cancel / Discard");
                    assert_eq!(rows[1], s.text("tabs.discardChanges"), "{tag}");
                }
            });

            // Cancel keeps tab, window, copy (parked as toast if it was open), and numbering intact.
            view.simulate_keystrokes("escape");
            view.run_until_parked();
            view.read(|cx| {
                assert_eq!(workspaces(cx).len(), 1, "{tag}: Cancel keeps window");
                assert_eq!(
                    viewer.read(cx).dialog_kind(),
                    None,
                    "{tag}: Cancel closes ConfirmClose"
                );
                assert_eq!(
                    viewer.read(cx).has_unapplied_numbering(cx),
                    has_num,
                    "{tag}: Cancel keeps numbering"
                );
                if has_opt {
                    assert!(
                        viewer.read(cx).is_eviction_protected(cx),
                        "{tag}: Cancel keeps Optimize copy"
                    );
                }
            });

            // Re-trigger and choose Discard: closes cleanly in ONE question.
            trigger(&restart_ready, &mut view);
            assert_eq!(
                view.read(|cx| viewer.read(cx).dialog_kind()),
                Some("confirm-close"),
                "{tag}: re-prompt"
            );
            let keys = if has_dirty {
                "down down enter"
            } else {
                "down enter"
            };
            view.simulate_keystrokes(keys);
            view.run_until_parked();
            match scope {
                Scope::Tab => {
                    // Closing the last tab closes or resets the window without a second dialog.
                    assert!(
                        view.read(|cx| workspaces(cx).is_empty()
                            || handle
                                .read(cx)
                                .is_ok_and(|w| w.active_viewer().is_none_or(|v| v != &viewer))),
                        "{tag}: Discard closes tab"
                    );
                }
                Scope::Window | Scope::Quit => {
                    assert_eq!(
                        view.read(|cx| workspaces(cx).len()),
                        0,
                        "{tag}: Discard closes"
                    );
                }
                Scope::UpdateRestart => {
                    assert_eq!(
                        restart_ready.get(),
                        Some(true),
                        "{tag}: Discard completes clicked update restart"
                    );
                    view.cx.update(clear_update_restart);
                }
            }
            // Clean up any remaining window before next cell.
            view.cx.update(|cx| {
                for h in workspaces(cx) {
                    let _ = h.update(cx, |_, window, _| window.remove_window());
                }
            });
            view.run_until_parked();
        }
    }

    // Extra checks:
    // (a) Managed whiteboard with dirty edits + unapplied Number Pages must ask (not auto-save silently).
    let (_wb_shared, wb_viewer) = open_unsaved_board(&root.join("wb"), cx);
    let (_, mut wb_view) = first_window(cx);
    wb_view.update(|window, cx| {
        wb_viewer.update(cx, |v, cx| {
            v.enter_unapplied_numbering_for_test("W-", window, cx);
        });
    });
    wb_view.run_until_parked();
    wb_view.cx.update(quit);
    wb_view.run_until_parked();
    wb_view.read(|cx| {
        assert_eq!(wb_viewer.read(cx).dialog_kind(), Some("confirm-close"));
        let (_, body, rows) = wb_viewer.read(cx).confirm_close_copy_for_test(cx).unwrap();
        let s = &cx.global::<Settings>().active.strings;
        assert!(body.contains(s.text("tabs.closeDiscardsNumbering")));
        assert_eq!(rows[1], s.text("status.saveChanges"));
    });
    wb_view.simulate_keystrokes("escape");
    wb_view.run_until_parked();
    wb_view.cx.update(|cx| {
        for h in workspaces(cx) {
            let _ = h.update(cx, |_, window, _| window.remove_window());
        }
    });
    wb_view.run_until_parked();

    // (b) Confirmations by real identity (no counters):
    // - Confirming running Optimize job `run` also covers the finished copy that same run produced.
    // - Changing only Number Pages prefix re-prompts; cross-window move still allows Number Pages.
    let (_, copy, h, mut view, viewer) = open_clean("identity", cx);
    let tab_id = view.read(|cx| h.read(cx).unwrap().owned_tabs().next().unwrap().0.clone());
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            let run = v.finish_optimize_for_test(copy.clone(), false, window, cx);
            let mut answers = Confirmations::default();
            answers.record(&Changes {
                jobs: vec![Job {
                    document: 0,
                    kind: JobKind::Optimize,
                    run,
                }],
                ..Default::default()
            });
            assert_eq!(
                v.may_close(Scope::Tab, false, &answers, window, cx),
                Decision::Ready,
                "stopping a running Optimize job covers the copy that run became"
            );
            v.close_optimize();
            v.enter_unapplied_numbering_for_test("P-", window, cx);
        });
    });
    view.run_until_parked();
    let num_answers = view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            assert!(
                v.snapshot(cx).is_some(),
                "cross-window move stays unchanged for Number Pages"
            );
            let first = v.unapplied_numbering(cx).unwrap();
            let mut num_answers = Confirmations::default();
            num_answers.record(&Changes {
                numbering: Some((tab_id.clone(), first)),
                ..Default::default()
            });
            assert_eq!(
                v.may_close(Scope::Tab, false, &num_answers, window, cx),
                Decision::Ready
            );
            v.enter_unapplied_numbering_for_test("Q-", window, cx);
            num_answers
        })
    });
    view.run_until_parked();
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            assert_eq!(
                v.may_close(Scope::Tab, false, &num_answers, window, cx),
                Decision::Prompted,
                "changing only the Number Pages prefix must re-prompt"
            );
        });
    });
    view.cx.update(|cx| {
        for h in workspaces(cx) {
            let _ = h.update(cx, |_, window, _| window.remove_window());
        }
    });
    view.run_until_parked();

    // (c) A committed PDF edit (`doc.dirty() == true`) ends a finished Optimize copy via
    //     `invalidate_optimize`, so ConfirmClose names Number Pages and does NOT name Optimize.
    let (_, copy, h, mut view, viewer) = open_clean("committed-edit", cx);
    let tab_id = view.read(|cx| h.read(cx).unwrap().owned_tabs().next().unwrap().0.clone());
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.finish_optimize_for_test(copy.clone(), false, window, cx);
            v.enter_unapplied_numbering_for_test("C-", window, cx);
        });
    });
    view.run_until_parked();
    let shared = view.read(|cx| viewer.read(cx).shared().cloned().unwrap());
    view.update(|_, cx| {
        shared.update(cx, |doc, cx| {
            add_note(doc.edits.as_mut().unwrap(), PAGE, [30., 150.], "committed");
            cx.notify();
        });
    });
    view.run_until_parked();
    view.read(|cx| {
        assert!(shared.read(cx).dirty());
        assert!(
            !viewer
                .read(cx)
                .view_jobs(cx)
                .any(|(_, slot)| matches!(slot, crate::viewport::ViewSlot::OptimizeReady(_))),
            "a committed edit must end the finished Optimize copy"
        );
    });
    view.cx.update(|cx| {
        let _ = h.update(cx, |w, window, cx| w.close_tab(&tab_id, window, cx));
    });
    view.run_until_parked();
    view.read(|cx| {
        assert_eq!(viewer.read(cx).dialog_kind(), Some("confirm-close"));
        let (_, body, rows) = viewer.read(cx).confirm_close_copy_for_test(cx).unwrap();
        let s = &cx.global::<Settings>().active.strings;
        let opt_line = s
            .text("tabs.closeDiscardsOptimize")
            .replace("{name}", "\u{2068}book.pdf\u{2069}");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1], s.text("status.saveChanges"));
        assert!(body.contains(s.text("tabs.closeDiscardsNumbering")));
        assert!(
            !body.contains(&opt_line),
            "invalidated Optimize copy must not be named in {body:?}"
        );
    });
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    view.cx.update(|cx| {
        for h in workspaces(cx) {
            let _ = h.update(cx, |_, window, _| window.remove_window());
        }
    });
    view.run_until_parked();
    let _ = std::fs::remove_dir_all(root);
}

#[gpui::test]
fn automatic_update_restart_holds_on_late_optimize_or_numbering_without_dialog(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("order-c-auto-race");
    for late_optimize in [true, false] {
        let dir = root.join(if late_optimize { "opt" } else { "num" });
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("book.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let copy = dir.join("candidate.pdf");
        std::fs::copy(&path, &copy).unwrap();
        cx.update(|cx| {
            let opt = test_session(cx);
            let opened = cx.global::<Session>().readers.inert_pdf_catalog(
                path.clone(),
                PAGE,
                serde_json::json!({}),
            );
            window::open(opt, vec![Seed::opened(Ok(opened))], None, cx);
        });
        cx.run_until_parked();
        let handle = cx.read(|cx| workspaces(cx).last().copied().unwrap());
        let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
        let viewer = view.read(|cx| handle.read(cx).unwrap().active_viewer().unwrap().clone());
        view.update(|window, cx| {
            window.activate_window();
            crate::application::present_for_test(cx);
            let session = cx.global_mut::<Session>();
            session.settled = true;
            session.writer = None;
            test_support::install_mock(StateSummary::Idle, cx);
            test_support::set_check_origin(Origin::Auto, cx);
        });
        view.run_until_parked();

        // Start automatic update restart while clean (restart_waits_for == None), then
        // let a copy finish or a page number be typed before settle_update_restart runs.
        let outcome = std::rc::Rc::new(std::cell::Cell::new(None));
        view.cx.update(|cx| {
            assert_eq!(restart_waits_for(Duration::from_secs(90), cx), None);
            let outcome = outcome.clone();
            begin_update_restart(move |res, _| outcome.set(Some(res)), cx);
        });
        view.update(|window, cx| {
            viewer.update(cx, |v, cx| {
                if late_optimize {
                    v.finish_hidden_optimize_for_test(copy.clone(), window, cx);
                } else {
                    v.enter_unapplied_numbering_for_test("R-", window, cx);
                }
            });
        });
        view.run_until_parked();

        let expected = if late_optimize {
            "updates.waitsForOptimize"
        } else {
            "updates.waitsForNumbering"
        };
        assert_eq!(
            outcome.get(),
            Some(Err(expected)),
            "automatic restart must hold with {expected}"
        );
        assert_eq!(
            view.read(|cx| viewer.read(cx).dialog_kind()),
            None,
            "automatic restart must never open ConfirmClose"
        );
        view.cx.update(|cx| {
            for h in workspaces(cx) {
                let _ = h.update(cx, |_, window, _| window.remove_window());
            }
        });
        view.run_until_parked();
    }
    let _ = std::fs::remove_dir_all(root);
}
