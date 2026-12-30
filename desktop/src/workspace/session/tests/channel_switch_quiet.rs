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
    let mut v = gpui::VisualTestContext::from_window(h.window(), cx);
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
