use super::*;
use crate::application::update::{
    self, Command, Origin, StateSummary, StatusAction, StatusKind, UpdateToastKind, test_support,
};
use evb_desktop::updates::Event;
use evb_updater::{APP_VERSION, Refusal, ReleaseTag};
use gpui::{Modifiers, px, size};

fn open_settings_window(
    dir: &Path,
    nightly_build: bool,
    initial_state: StateSummary,
    height: f32,
    cx: &mut gpui::TestAppContext,
) -> (WorkspaceHandle, gpui::VisualTestContext) {
    cx.update(|cx| {
        let options = test_session(cx);
        cx.set_global(Settings::load(Some(dir)));
        test_support::install_mock(initial_state, cx);
        test_support::native_build(nightly_build, cx);
        window::open(options, vec![], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut visual = gpui::VisualTestContext::from_window(handle.window(), cx);
    visual.simulate_resize(size(px(1200.), px(height)));
    handle
        .update(&mut visual, |workspace, window, cx| {
            let viewer = workspace.active_viewer().cloned().unwrap();
            viewer.update(cx, |v, cx| v.open_settings_page(window, cx));
        })
        .unwrap();
    visual.run_until_parked();
    (handle, visual)
}

fn click(id: &'static str, visual: &mut gpui::VisualTestContext) {
    let bounds = visual
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("expected control `{id}` to be rendered"));
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}

fn toast_count(handle: WorkspaceHandle, visual: &mut gpui::VisualTestContext) -> usize {
    visual.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .toasts()
            .read(cx)
            .dismissible_count()
    })
}

fn finish(
    attempt: u64,
    event: Event,
    next_state: StateSummary,
    visual: &mut gpui::VisualTestContext,
) {
    visual.cx.update(|cx| {
        test_support::finish_check(attempt, event, next_state, cx);
    });
    visual.run_until_parked();
}

#[gpui::test]
fn turning_nightly_switch_off_clears_offer_quietly_without_checking_or_notice(
    cx: &mut gpui::TestAppContext,
) {
    // 1. Turning OFF without an offer: quiet check, no "Checking...", no toast, controls stay put.
    {
        let dir = tempfile::tempdir().unwrap();
        let (handle, mut visual) =
            open_settings_window(dir.path(), true, StateSummary::Idle, 3000., cx);
        let check_before = visual.debug_bounds("settings-check-updates").unwrap();
        let switch_before = visual.debug_bounds("settings-get-nightly").unwrap();

        click("settings-get-nightly", &mut visual);

        assert_eq!(
            visual.debug_bounds("settings-check-updates"),
            Some(check_before)
        );
        assert_eq!(
            visual.debug_bounds("settings-get-nightly"),
            Some(switch_before)
        );
        assert_eq!(toast_count(handle, &mut visual), 0);
        let attempt = visual.update(|_, cx| {
            assert_eq!(
                Settings::load(Some(dir.path())).native_nightly(),
                Some(false)
            );
            assert_eq!(update::nightly_choice(cx), Some(false));
            assert_eq!(update::toast(cx), None);
            assert_eq!(
                update::panel_status(cx),
                None,
                "turning Nightly off must not show Checking... in Settings"
            );
            let status = update::status_presentation(cx).unwrap();
            assert_eq!(status.action, Some(StatusAction::Check));
            assert_eq!(status.announcement, None);
            assert!(Command::Check.enabled(cx));
            test_support::check_attempt(cx)
        });

        finish(
            attempt,
            Event::UpToDate(ReleaseTag::parse_version(APP_VERSION)),
            StateSummary::Idle,
            &mut visual,
        );
        assert_eq!(toast_count(handle, &mut visual), 0);
        visual.read(|cx| {
            assert_eq!(update::toast(cx), None);
            assert_eq!(update::panel_status(cx), None);
        });
        let _ = handle.update(&mut visual, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }

    // 2. Turning OFF with an Available Nightly offer: offer goes at once everywhere; a newer
    //    Stable from the quiet check appears in the page and status bar without a toast.
    {
        let dir = tempfile::tempdir().unwrap();
        let (handle, mut visual) = open_settings_window(
            dir.path(),
            true,
            StateSummary::Available {
                version: "0.2.3-nightly.20261229.1".into(),
            },
            3000.,
            cx,
        );
        assert!(visual.debug_bounds("settings-updates-download").is_some());
        assert_eq!(
            visual.read(|cx| update::status_presentation(cx).unwrap().kind),
            StatusKind::Available
        );

        click("settings-get-nightly", &mut visual);

        assert!(visual.debug_bounds("settings-updates-download").is_none());
        assert_eq!(toast_count(handle, &mut visual), 0);
        let attempt = visual.read(|cx| {
            assert_eq!(update::panel_status(cx), None);
            assert_eq!(update::toast(cx), None);
            let status = update::status_presentation(cx).unwrap();
            assert_ne!(status.kind, StatusKind::Available);
            assert_eq!(status.action, Some(StatusAction::Check));
            assert_eq!(status.announcement, None);
            test_support::check_attempt(cx)
        });

        finish(
            attempt,
            Event::Available,
            StateSummary::Available {
                version: "0.2.4".into(),
            },
            &mut visual,
        );
        assert!(visual.debug_bounds("settings-updates-download").is_some());
        assert_eq!(toast_count(handle, &mut visual), 0);
        visual.read(|cx| {
            assert!(update::panel_status(cx).unwrap().text.contains("0.2.4"));
            assert_eq!(
                update::status_presentation(cx).unwrap().kind,
                StatusKind::Available
            );
            assert_eq!(update::toast(cx), None);
        });
        let _ = handle.update(&mut visual, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }

    // 3. Turning OFF with a downloaded Nightly (Ready): disappears at once, cannot be installed.
    {
        let dir = tempfile::tempdir().unwrap();
        let (handle, mut visual) = open_settings_window(
            dir.path(),
            true,
            StateSummary::Ready {
                version: "0.2.3-nightly.20261229.1".into(),
            },
            3000.,
            cx,
        );
        assert!(visual.debug_bounds("settings-updates-install").is_some());
        assert!(visual.read(|cx| Command::Install.enabled(cx)));

        click("settings-get-nightly", &mut visual);

        assert!(visual.debug_bounds("settings-updates-install").is_none());
        assert_eq!(toast_count(handle, &mut visual), 0);
        let attempt = visual.read(|cx| {
            assert!(!Command::Install.enabled(cx));
            assert_eq!(update::panel_status(cx), None);
            assert_eq!(update::toast(cx), None);
            let status = update::status_presentation(cx).unwrap();
            assert_ne!(status.kind, StatusKind::Ready);
            assert_eq!(status.announcement, None);
            test_support::check_attempt(cx)
        });

        finish(
            attempt,
            Event::Refused(Refusal::Unavailable("offline".into())),
            StateSummary::Idle,
            &mut visual,
        );
        assert_eq!(toast_count(handle, &mut visual), 0);
        visual.read(|cx| {
            assert_eq!(update::toast(cx), None);
            assert_eq!(update::panel_status(cx), None);
        });
        let _ = handle.update(&mut visual, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }
}

#[gpui::test]
fn turning_nightly_switch_on_checks_quietly_for_offer_up_to_date_and_failure(
    cx: &mut gpui::TestAppContext,
) {
    // 1. Turning ON with a Nightly available while Updates is on screen: offer appears in page
    //    and status bar, no notice repeats it.
    {
        let dir = tempfile::tempdir().unwrap();
        let (handle, mut visual) =
            open_settings_window(dir.path(), false, StateSummary::Idle, 3000., cx);
        let check_before = visual.debug_bounds("settings-check-updates").unwrap();

        click("settings-get-nightly", &mut visual);

        assert_eq!(
            visual.debug_bounds("settings-check-updates"),
            Some(check_before)
        );
        let attempt = visual.read(|cx| {
            assert_eq!(update::nightly_choice(cx), Some(true));
            assert_eq!(update::panel_status(cx), None);
            assert_eq!(update::toast(cx), None);
            assert_eq!(update::status_presentation(cx).unwrap().announcement, None);
            test_support::check_attempt(cx)
        });

        finish(
            attempt,
            Event::Available,
            StateSummary::Available {
                version: "0.2.3-nightly.20261229.1".into(),
            },
            &mut visual,
        );
        assert!(visual.debug_bounds("settings-updates-download").is_some());
        assert_eq!(toast_count(handle, &mut visual), 0);
        visual.read(|cx| {
            assert!(
                update::panel_status(cx)
                    .unwrap()
                    .text
                    .contains("0.2.3-nightly.20261229.1")
            );
            assert_eq!(
                update::status_presentation(cx).unwrap().kind,
                StatusKind::Available
            );
            assert_eq!(update::toast(cx), None);
        });
        let _ = handle.update(&mut visual, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }

    // 2. Turning ON, leaving Settings before the slow Nightly answer arrives: offer appears in
    //    status bar and toast, as after any automatic check.
    {
        let dir = tempfile::tempdir().unwrap();
        let (handle, mut visual) =
            open_settings_window(dir.path(), false, StateSummary::Idle, 3000., cx);
        click("settings-get-nightly", &mut visual);
        let attempt = visual.read(test_support::check_attempt);

        click("start-rail-recent-label", &mut visual);

        finish(
            attempt,
            Event::Available,
            StateSummary::Available {
                version: "0.2.3-nightly.20261229.1".into(),
            },
            &mut visual,
        );
        assert_eq!(toast_count(handle, &mut visual), 1);
        visual.read(|cx| {
            assert!(matches!(
                update::toast(cx).map(|t| t.kind),
                Some(UpdateToastKind::OfferAvailable { version })
                    if version == "0.2.3-nightly.20261229.1"
            ));
            assert_eq!(
                update::status_presentation(cx).unwrap().kind,
                StatusKind::Available
            );
        });
        let _ = handle.update(&mut visual, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }

    // 3. Turning ON when up to date or failed: no notice, normal state.
    for event in [
        Event::UpToDate(ReleaseTag::parse_version(APP_VERSION)),
        Event::Refused(Refusal::Unavailable("offline".into())),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (handle, mut visual) =
            open_settings_window(dir.path(), false, StateSummary::Idle, 3000., cx);
        click("settings-get-nightly", &mut visual);
        let attempt = visual.read(test_support::check_attempt);

        finish(attempt, event, StateSummary::Idle, &mut visual);
        assert_eq!(toast_count(handle, &mut visual), 0);
        visual.read(|cx| {
            assert_eq!(update::toast(cx), None);
            assert_eq!(update::panel_status(cx), None);
        });
        let _ = handle.update(&mut visual, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }
}

#[gpui::test]
fn manual_check_for_updates_suppresses_toast_only_while_settings_updates_is_on_screen(
    cx: &mut gpui::TestAppContext,
) {
    // 1. Updates section on screen: button and menu command still show Checking... and put the
    //    answer in Settings, with no duplicate toast (and closing Settings does not pop one).
    {
        let dir = tempfile::tempdir().unwrap();
        let (handle, mut visual) =
            open_settings_window(dir.path(), false, StateSummary::Idle, 3000., cx);

        click("settings-check-updates", &mut visual);
        let attempt = visual.read(|cx| {
            assert!(update::panel_status(cx).is_some());
            assert!(
                update::status_presentation(cx)
                    .unwrap()
                    .announcement
                    .is_some()
            );
            test_support::check_attempt(cx)
        });
        finish(
            attempt,
            Event::UpToDate(ReleaseTag::parse_version(APP_VERSION)),
            StateSummary::Idle,
            &mut visual,
        );
        assert_eq!(toast_count(handle, &mut visual), 0);
        visual.read(|cx| {
            assert!(update::panel_status(cx).is_some());
            assert_eq!(update::toast(cx), None);
        });

        // Menu command with a failed check while Updates is on screen: error in page, no toast.
        visual.dispatch_action(crate::shell::commands::CheckForUpdates);
        visual.run_until_parked();
        let attempt = visual.read(test_support::check_attempt);
        finish(
            attempt,
            Event::Refused(Refusal::Unavailable("offline".into())),
            StateSummary::Idle,
            &mut visual,
        );
        assert_eq!(toast_count(handle, &mut visual), 0);
        visual.read(|cx| {
            assert!(update::panel_status(cx).unwrap().error);
            assert_eq!(update::toast(cx), None);
        });

        // Closing Settings afterwards must not resurrect a suppressed notice.
        click("start-rail-recent-label", &mut visual);
        assert_eq!(toast_count(handle, &mut visual), 0);

        let _ = handle.update(&mut visual, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }

    // 2. Settings open but scrolled to the top (Updates below the fold): menu command shows toast.
    {
        let dir = tempfile::tempdir().unwrap();
        let (handle, mut visual) =
            open_settings_window(dir.path(), false, StateSummary::Idle, 650., cx);
        visual.dispatch_action(crate::shell::commands::CheckForUpdates);
        visual.run_until_parked();
        let attempt = visual.read(test_support::check_attempt);
        finish(
            attempt,
            Event::UpToDate(ReleaseTag::parse_version(APP_VERSION)),
            StateSummary::Idle,
            &mut visual,
        );
        assert_eq!(toast_count(handle, &mut visual), 1);
        assert!(visual.read(|cx| matches!(
            update::toast(cx).map(|t| t.kind),
            Some(UpdateToastKind::UpToDate(_))
        )));
        let _ = handle.update(&mut visual, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }

    // 3. Settings open with Updates filtered out by search: menu command shows toast.
    {
        let dir = tempfile::tempdir().unwrap();
        let (handle, mut visual) =
            open_settings_window(dir.path(), false, StateSummary::Idle, 3000., cx);
        visual.simulate_input("zoom");
        visual.run_until_parked();
        assert!(visual.debug_bounds("settings-section-updates").is_none());

        visual.dispatch_action(crate::shell::commands::CheckForUpdates);
        visual.run_until_parked();
        let attempt = visual.read(test_support::check_attempt);
        finish(
            attempt,
            Event::Refused(Refusal::Unavailable("offline".into())),
            StateSummary::Idle,
            &mut visual,
        );
        assert_eq!(toast_count(handle, &mut visual), 1);
        assert!(visual.read(|cx| matches!(
            update::toast(cx).map(|t| t.kind),
            Some(UpdateToastKind::Error { .. })
        )));
        let _ = handle.update(&mut visual, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }

    // 4. With Settings Updates on screen, CopyKept and InstallFailed still show their notice.
    for (event, origin, was_installing, expected_key) in [
        (
            Event::CopyKept(PathBuf::from("/tmp/EVB Viewer.app")),
            Origin::Auto,
            false,
            "updates.copyKept",
        ),
        (
            Event::InstallFailed("installer exited 2".into()),
            Origin::Manual,
            true,
            "updates.installFailed",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (handle, mut visual) =
            open_settings_window(dir.path(), false, StateSummary::Idle, 3000., cx);
        assert!(visual.cx.read(updates_settings_visible));

        visual.cx.update(|cx| {
            test_support::simulate_event(
                event,
                StateSummary::Idle,
                origin,
                false,
                was_installing,
                false,
                cx,
            );
        });
        visual.run_until_parked();
        assert_eq!(toast_count(handle, &mut visual), 1);
        assert!(visual.read(|cx| matches!(
            update::toast(cx).map(|t| t.kind),
            Some(UpdateToastKind::Error { key, .. }) if key == expected_key
        )));
        let _ = handle.update(&mut visual, |_, window, _| window.remove_window());
        cx.run_until_parked();
    }
}

#[gpui::test]
fn quick_double_switch_drops_slow_earlier_answer_and_preserves_failed_save(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (handle, mut visual) =
        open_settings_window(dir.path(), false, StateSummary::Idle, 3000., cx);

    // Quick double switch: ON (slow Nightly check starts), then OFF before it answers.
    click("settings-get-nightly", &mut visual);
    let nightly_attempt = visual.read(|cx| {
        assert_eq!(update::nightly_choice(cx), Some(true));
        test_support::check_attempt(cx)
    });

    click("settings-get-nightly", &mut visual);
    let stable_attempt = visual.read(|cx| {
        assert_eq!(update::nightly_choice(cx), Some(false));
        let attempt = test_support::check_attempt(cx);
        assert_ne!(attempt, nightly_attempt);
        attempt
    });

    // Late answer from the earlier Nightly channel is dropped.
    finish(
        nightly_attempt,
        Event::Available,
        StateSummary::Available {
            version: "0.2.3-nightly.20261229.1".into(),
        },
        &mut visual,
    );
    assert!(visual.debug_bounds("settings-updates-download").is_none());
    assert_eq!(toast_count(handle, &mut visual), 0);
    visual.read(|cx| {
        assert_eq!(test_support::summary(cx), StateSummary::Checking);
        assert_eq!(update::toast(cx), None);
        assert_eq!(update::nightly_choice(cx), Some(false));
    });

    // Current Stable check finishes quietly.
    finish(
        stable_attempt,
        Event::UpToDate(ReleaseTag::parse_version(APP_VERSION)),
        StateSummary::Idle,
        &mut visual,
    );
    assert_eq!(toast_count(handle, &mut visual), 0);
    visual.read(|cx| {
        assert_eq!(test_support::summary(cx), StateSummary::Idle);
        assert_eq!(update::toast(cx), None);
        assert_eq!(
            Settings::load(Some(dir.path())).native_nightly(),
            Some(false)
        );
    });

    // Existing rules for a failed save stay: conflicting file keeps old choice and shows error.
    std::fs::write(dir.path().join("settings.json"), b"concurrent edit").unwrap();
    click("settings-get-nightly", &mut visual);
    visual.read(|cx| {
        assert_eq!(update::nightly_choice(cx), Some(false));
        assert!(matches!(
            update::toast(cx).map(|t| t.kind),
            Some(UpdateToastKind::Error {
                key: "errors.settings.save",
                ..
            })
        ));
    });
    let _ = handle.update(&mut visual, |_, window, _| window.remove_window());
    cx.run_until_parked();
}
