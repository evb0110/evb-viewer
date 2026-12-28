use super::*;
use crate::application::update::{
    self, Command, Origin, StateSummary, UpdateToastKind, test_support,
};
use evb_desktop::updates::Event;
use evb_updater::{APP_VERSION, Refusal, ReleaseTag};
use gpui::{Modifiers, px, size};

fn settings_win(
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
        assert_eq!((update::panel_status(cx), update::toast(cx)), (None, None));
    });
    let up = Event::UpToDate(ReleaseTag::parse_version(APP_VERSION));
    send(up, Origin::Auto, false, &v);
    v.read(|cx| assert_eq!((toasts(h, cx), update::toast(cx)), (0, None)));
}

#[gpui::test]
fn install_failure_still_shows_notice_while_settings_hides_check_answers(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, v) = settings_win(dir.path(), false, StateSummary::Idle, cx);
    let err = Event::Refused(Refusal::Unavailable("offline".into()));
    send(err, Origin::Manual, false, &v);
    v.read(|cx| {
        assert_eq!(toasts(h, cx), 0);
        assert!(update::panel_status(cx).unwrap().error);
    });
    let copy = Event::CopyKept(PathBuf::from("/tmp/EVB Viewer.app"));
    let fail = Event::InstallFailed("installer exited 2".into());
    for (ev, orig, inst, want) in [
        (copy, Origin::Auto, false, "updates.copyKept"),
        (fail, Origin::Manual, true, "updates.installFailed"),
    ] {
        send(ev, orig, inst, &v);
        v.read(|cx| {
            assert_eq!(toasts(h, cx), 1);
            let k = update::toast(cx).map(|t| t.kind);
            assert!(matches!(k, Some(UpdateToastKind::Error { key, .. }) if key == want));
        });
    }
}
