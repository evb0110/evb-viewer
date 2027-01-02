//! Resting on a Recent row opens its file unseen, and the click takes that over. No engine runs here: a
//! file can only appear if the reader held for it is the one the click finds.
use super::*;
use gpui::{Modifiers, TestAppContext, VisualTestContext, point, px};
use std::time::Duration;

const PAGE: crate::layout::PageBox = crate::layout::PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};

struct Start {
    _profile: tempfile::TempDir,
    /// Newest first, as the rows are.
    files: Vec<PathBuf>,
    view: VisualTestContext,
}

/// A Start page with two Recent files, and the readers an engine would give them.
fn start(cx: &mut TestAppContext) -> (Start, Vec<Opened>) {
    let profile = tempfile::tempdir().unwrap();
    let files: Vec<_> = ["first.pdf", "second.pdf"]
        .map(|name| profile.path().join(name))
        .into();
    let mut recent = Recent::load(Some(profile.path()), false).unwrap();
    for file in files.iter().rev() {
        std::fs::write(file, b"%PDF-1.4\n").unwrap();
        assert!(recent.opened(file).unwrap());
    }
    cx.executor().allow_parking();
    let readers = cx.update(|cx| {
        let options = test_session(cx);
        install(
            Some(profile.path().to_owned()),
            None,
            recent,
            options.clone(),
            (900., 672.),
            cx,
        );
        crate::application::present_for_test(cx);
        window::open(options, vec![Seed::blank()], None, cx);
        let readers = &cx.global::<Session>().readers;
        files
            .iter()
            .map(|file| readers.inert_pdf(file.clone(), PAGE))
            .collect()
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| window.draw(cx).clear(cx));
    let start = Start {
        _profile: profile,
        files,
        view,
    };
    (start, readers)
}

impl Start {
    fn row(&mut self, index: usize) -> gpui::Point<gpui::Pixels> {
        // The middle of a row is its folder button.
        let row: &'static str = ["recent-name-0", "recent-name-1"][index];
        self.view.debug_bounds(row).unwrap().center()
    }

    fn point_at(&mut self, index: usize) {
        let row = self.row(index);
        self.view
            .simulate_mouse_move(row, None, Modifiers::default());
        self.view.run_until_parked();
    }

    fn leave(&mut self) {
        self.view
            .simulate_mouse_move(point(px(2.), px(2.)), None, Modifiers::default());
        self.view.run_until_parked();
    }

    fn pass(&mut self, milliseconds: u64) {
        self.view
            .executor()
            .advance_clock(Duration::from_millis(milliseconds));
        self.view.run_until_parked();
    }

    fn holders(&self, index: usize) -> usize {
        self.view
            .read(|cx| cx.global::<Session>().readers.holders(&self.files[index]))
    }

    fn wait_for_hold(&mut self, index: usize) {
        // The worker acquires its reader before the foreground task starts the expiry timer.
        self.until("the row holds its file", |start| {
            start
                .view
                .read(|cx| crate::application::ahead::held_for_test(&start.files[index], cx))
        });
        assert_eq!(self.holders(index), 2);
    }

    /// Files are opened on a thread of their own.
    fn until(&mut self, what: &str, done: impl Fn(&mut Self) -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            self.view.run_until_parked();
            if done(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("never happened: {what}");
    }

    fn recent(&self) -> Vec<PathBuf> {
        self.view
            .read(|cx| recent_files(cx).into_iter().map(|(_, path)| path).collect())
    }

    fn shown(&self) -> Option<PathBuf> {
        self.view.read(|cx| {
            let workspace = workspaces(cx)[0].read(cx).unwrap();
            let viewer = workspace.agent_tabs().1[0].3.clone();
            let shared = viewer.read(cx).shared().cloned()?;
            Some(shared.read(cx).view_path())
        })
    }

    /// Rests on the first row until its file is held by nobody else.
    fn rest_on_first(&mut self, mut readers: Vec<Opened>) -> Vec<Opened> {
        self.point_at(0);
        self.pass(80);
        self.wait_for_hold(0);
        drop(readers.remove(0));
        assert_eq!(self.holders(0), 1);
        readers
    }
}

#[gpui::test]
fn resting_on_a_recent_row_opens_its_file_unseen_until_the_mouse_moves_on(cx: &mut TestAppContext) {
    let (mut start, readers) = start(cx);
    let before = start.recent();
    start.point_at(0);
    start.pass(79);
    assert_eq!(start.holders(0), 1, "the mouse only passed");
    let readers = start.rest_on_first(readers);
    assert_eq!(start.recent(), before);
    assert_eq!(start.shown(), None);
    // The next row takes its place, and only one file waits at a time.
    start.point_at(1);
    assert_eq!(start.holders(0), 0);
    start.pass(80);
    start.wait_for_hold(1);
    start.leave();
    assert_eq!(start.holders(1), 1);
    assert_eq!(start.recent(), before);
    drop(readers);
}

#[gpui::test]
fn a_file_nobody_clicks_is_let_go_after_a_few_seconds(cx: &mut TestAppContext) {
    let (mut start, readers) = start(cx);
    let _readers = start.rest_on_first(readers);
    start.pass(4_900);
    assert_eq!(start.holders(0), 1);
    start.pass(200);
    assert_eq!(start.holders(0), 0);
}

#[gpui::test]
fn the_click_takes_over_the_file_held_for_it(cx: &mut TestAppContext) {
    let (mut start, readers) = start(cx);
    let _readers = start.rest_on_first(readers);
    let row = start.row(0);
    start.view.simulate_click(row, Modifiers::default());
    // The hand moves on before the page is there.
    start.leave();
    let file = start.files[0].clone();
    start.until("the page appears", |start| {
        start.shown() == Some(file.clone())
    });
    // The queue has it now, so nothing keeps it from closing.
    start.view.run_until_parked();
    let held = start.holders(0);
    start.pass(6_000);
    assert_eq!(start.holders(0), held);
}

#[gpui::test]
fn the_button_going_down_does_not_wait_for_a_rest(cx: &mut TestAppContext) {
    let (mut start, readers) = start(cx);
    let row = start.row(1);
    start
        .view
        .simulate_mouse_down(row, gpui::MouseButton::Left, Modifiers::default());
    start.wait_for_hold(1);
    drop(readers);
}

#[gpui::test]
fn a_file_changed_after_the_rest_is_read_again(cx: &mut TestAppContext) {
    let (mut start, readers) = start(cx);
    let _readers = start.rest_on_first(readers);
    std::fs::write(&start.files[0], b"%PDF-1.4\n% other pages\n").unwrap();
    let row = start.row(0);
    start.view.simulate_click(row, Modifiers::default());
    start.until("the click is answered", |start| {
        start.holders(0) == 0 && start.view.read(crate::application::pending) == 0
    });
    assert_eq!(start.shown(), None, "the old pages must not appear");
}

#[gpui::test]
fn reopen_proof_rejects_a_rewritten_hover_at_the_same_size_and_time(cx: &mut TestAppContext) {
    let (mut start, readers) = start(cx);
    let _readers = start.rest_on_first(readers);
    let file = &start.files[0];
    let time = std::fs::metadata(file).unwrap().modified().unwrap();
    std::fs::write(file, b"%PDF-1.5\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(time)
        .unwrap();
    let row = start.row(0);
    start.view.simulate_click(row, Modifiers::default());
    start.until("the queue settles", |start| {
        start.view.read(crate::application::pending) == 0
    });
    assert_eq!(start.shown(), None, "the hover must not supply old pages");
}

/// The history writer reads file dates, and a share that stopped answering holds it up.
#[gpui::test]
fn a_recent_file_opens_while_the_history_writer_is_held_up(cx: &mut TestAppContext) {
    let (mut start, readers) = start(cx);
    start
        .view
        .update(|_, cx| crate::workspace::session::history::stop_writer_for_test(cx));
    start.view.run_until_parked();
    let file = start.files[1].clone();
    start.view.update(|_, cx| open_recent(file.clone(), cx));
    start.until("the page appears", |start| {
        start.shown() == Some(file.clone())
    });
    drop(readers);
}

#[gpui::test]
fn a_clicked_recent_row_stays_pressed_until_opening_fails(cx: &mut TestAppContext) {
    use crate::application;

    let (mut start, _readers) = start(cx);
    start
        .view
        .update(|_, cx| application::install_test_workspace(cx));
    let row = start.view.debug_bounds("recent-row-0").unwrap();
    let name = start.row(0);
    start.view.simulate_click(name, Modifiers::default());
    start.point_at(1);
    assert_eq!(start.view.debug_bounds("recent-pressed-0"), Some(row));
    start.view.update(|_, cx| {
        application::refuse_for_test(&[(start.files[0].clone(), "file-type")], cx);
        application::present_for_test(cx);
    });
    start.view.run_until_parked();
    assert_eq!(start.view.debug_bounds("recent-row-0"), Some(row));
    assert!(start.view.debug_bounds("recent-pressed-0").is_none());
}

#[gpui::test]
fn a_recent_open_is_in_the_queue_before_the_click_returns_and_cancel_keeps_the_row(
    cx: &mut TestAppContext,
) {
    let (mut start, _readers) = start(cx);
    let gone = start.files[0].clone();
    std::fs::remove_file(&gone).unwrap();
    start.view.update(|_, cx| {
        crate::application::install_test_workspace(cx); // Hold all probe slots.
        open_recent_in_new_tab(gone.clone(), cx);
        assert_eq!(crate::application::queued_for_test(cx), [gone]);
        crate::application::cancel(cx);
        crate::application::present_for_test(cx);
    });
    start.view.run_until_parked();
    assert_eq!(start.recent(), start.files);
    assert!(start.shown().is_none());
}

#[gpui::test]
fn last_session_reopens_only_on_click_and_forgets_removed_files(cx: &mut TestAppContext) {
    let (mut start, _readers) = start(cx);
    let [first, second]: [PathBuf; 2] = start.files.clone().try_into().unwrap();
    start.view.update(|_, cx| {
        remember_session(vec![second.clone(), first.clone(), second.clone()], cx);
        retry_recent(cx);
    });
    start.until("the last session is loaded", |start| {
        start.view.read(last_session_count) == 2
    });
    assert!(start.shown().is_none());
    start.view.update(|window, cx| window.draw(cx).clear(cx));
    let click = start
        .view
        .debug_bounds("reopen-last-session")
        .unwrap()
        .center();
    start.view.simulate_click(click, Modifiers::none());
    start.until("the previous active file opens last", |start| {
        start.view.read(|cx| {
            let workspace = workspaces(cx)[0].read(cx).unwrap();
            workspace.session_files(cx) == start.files
                && workspace
                    .active_viewer()
                    .and_then(|v| v.read(cx).file(cx))
                    .as_ref()
                    == Some(&second)
        })
    });
    start.view.update(|_, cx| remove_recent(first, cx));
    start.until("removed file is forgotten", |start| {
        start.view.read(last_session_count) == 1
    });
    start.view.update(|_, cx| clear_recent(cx));
    start.until("history cleared", |start| start.recent().is_empty());
    assert_eq!(start.view.read(last_session_count), 0);
}

#[gpui::test]
fn a_recent_file_that_is_gone_leaves_the_list(cx: &mut TestAppContext) {
    let (mut start, readers) = start(cx);
    let (first, second) = (start.files[0].clone(), start.files[1].clone());
    std::fs::remove_file(&second).unwrap();
    start.view.update(|_, cx| open_recent(second.clone(), cx));
    start.until("the row goes", |start| start.recent() == [first.clone()]);
    assert_eq!(start.shown(), None);
    drop(readers);
}

#[gpui::test]
fn a_deleted_recent_file_in_an_empty_readable_folder_leaves_the_list_while_missing_folder_stays(
    cx: &mut TestAppContext,
) {
    let profile = tempfile::tempdir().unwrap();
    let empty_dir = profile.path().join("empty_folder");
    let vanished_dir = profile.path().join("vanished_folder");
    let offline_mount = profile.path().join("offline_mount");
    let offline_books = offline_mount.join("books");
    std::fs::create_dir(&empty_dir).unwrap();
    std::fs::create_dir(&vanished_dir).unwrap();
    std::fs::create_dir_all(&offline_books).unwrap();
    let in_empty = empty_dir.join("gone.pdf");
    let in_vanished = vanished_dir.join("vanished.pdf");
    let in_offline = offline_books.join("offline.pdf");
    let mut recent = Recent::load(Some(profile.path()), false).unwrap();
    for file in [&in_offline, &in_vanished, &in_empty] {
        std::fs::write(file, b"%PDF-1.4\n").unwrap();
        assert!(recent.opened(file).unwrap());
    }
    std::fs::remove_file(&in_empty).unwrap();
    std::fs::remove_dir_all(&vanished_dir).unwrap();
    std::fs::remove_dir_all(&offline_books).unwrap();

    cx.executor().allow_parking();
    cx.update(|cx| {
        let options = test_session(cx);
        install(
            Some(profile.path().to_owned()),
            None,
            recent,
            options.clone(),
            (900., 672.),
            cx,
        );
        crate::application::present_for_test(cx);
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut start = Start {
        _profile: profile,
        files: vec![in_empty.clone(), in_vanished.clone(), in_offline.clone()],
        view: VisualTestContext::from_window(handle.window(), cx),
    };
    start.view.update(|window, cx| window.draw(cx).clear(cx));

    // File deleted inside an empty readable local folder: removed with the 0.2.2 notice.
    start.view.update(|_, cx| open_recent(in_empty.clone(), cx));
    start.until("empty-folder file leaves recent", |start| {
        start.recent() == [in_vanished.clone(), in_offline.clone()]
    });
    let notice = handle
        .update(&mut start.view, |w, _, cx| {
            let tab = w.agent_tabs().1[0].3.clone();
            tab.update(cx, |v, cx| v.notice(cx).map(|t| t.title.to_string()))
        })
        .unwrap();
    assert_eq!(
        notice.as_deref(),
        Some("Recent file is no longer available")
    );

    // File whose own folder was deleted under a non-empty parent folder: also leaves Recent.
    start
        .view
        .update(|_, cx| open_recent(in_vanished.clone(), cx));
    start.until("vanished-folder file leaves recent", |start| {
        start.recent() == [in_offline.clone()]
    });

    // File under a missing subfolder of an empty folder: treated as an absent mount on Unix
    // (stays in Recent), while Windows `is_gone` intentionally skips the empty-folder check.
    start
        .view
        .update(|_, cx| open_recent(in_offline.clone(), cx));
    if cfg!(windows) {
        start.until("missing-subfolder file leaves recent on Windows", |start| {
            start.recent().is_empty()
        });
    } else {
        start.until("open queue finishes", |start| {
            start.view.read(|cx| crate::application::pending(cx) == 0)
        });
        crate::workspace::session::history::drain_recent_for_test(cx);
        assert_eq!(start.recent(), [in_offline]);
    }
}

#[gpui::test]
fn remove_unavailable_takes_out_gone_files_and_keeps_offline_ones(cx: &mut TestAppContext) {
    use crate::workspace::{actions, recent, window::RECENT_RESTORE_TOAST_ID};

    let (mut start, readers) = start(cx);
    let list = start.files[0].with_file_name("recentFiles.json");
    let shown = |start: &mut Start| {
        start.view.update(|window, cx| window.draw(cx).clear(cx));
        let button = start.view.debug_bounds("recent-remove-unavailable");
        let in_menu = start.view.read(|cx| {
            let menu = actions::context(cx, str::to_owned).recent;
            menu.iter().any(|item| {
                matches!(item, gpui::MenuItem::Action { name, .. }
                    if name.as_str() == "menu.removeUnavailableRecentFiles")
            })
        });
        assert_eq!(button.is_some(), in_menu);
        button
    };
    let unavailable = |start: &Start| {
        start.view.read(|cx| {
            let entries = recent_entries(cx).iter();
            entries.filter(|entry| entry.unavailable()).count()
        })
    };
    assert!(shown(&mut start).is_none(), "every file is there");

    let offline = recent::tests::absent_volume()
        .join("Books")
        .join("away.pdf");
    let mut stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    let mut away = stored["files"][1].clone();
    away["originalPath"] = offline.to_string_lossy().into_owned().into();
    away["fileName"] = "away.pdf".into();
    away["timestamp"] = 1.into();
    stored["files"].as_array_mut().unwrap().push(away);
    std::fs::write(&list, stored.to_string()).unwrap();
    start.view.update(|_, cx| retry_recent(cx));
    start.until("the offline file is marked", |start| {
        unavailable(start) == 1
    });
    assert!(shown(&mut start).is_none(), "an offline file is not gone");
    let mut seen = start.view.read(crate::application::probe_seq_for_test);
    start.view.update(|_, cx| open_recent(offline.clone(), cx));
    wait_for_open(&mut start.view, &mut seen);
    assert!(start.recent().contains(&offline));

    let (first, second) = (start.files[0].clone(), start.files[1].clone());
    std::fs::remove_file(&second).unwrap();
    start.view.update(|_, cx| retry_recent(cx));
    start.until("the gone file is marked", |start| unavailable(start) == 2);
    let button = shown(&mut start).unwrap().center();
    start.view.simulate_click(button, Modifiers::default());
    let kept = [first.clone(), offline.clone()];
    start.until("the gone file leaves", |start| start.recent() == kept);
    assert!(shown(&mut start).is_none());
    let saved = || -> Vec<PathBuf> {
        let saved = Recent::load(Some(list.parent().unwrap()), false).unwrap();
        let entries = saved.entries().iter();
        entries
            .map(|entry| PathBuf::from(&entry.original_path))
            .collect()
    };
    assert_eq!(saved(), kept);
    assert!(first.is_file());

    let toasts = start
        .view
        .read(|cx| workspaces(cx)[0].read(cx).unwrap().toasts());
    start.until("Undo is offered", |start| {
        start.view.read(|cx| {
            let toasts = toasts.read(cx);
            toasts.item_for_test(RECENT_RESTORE_TOAST_ID).is_some()
        })
    });
    start.view.update(|window, cx| {
        let item = toasts.read(cx).item_for_test(RECENT_RESTORE_TOAST_ID);
        let undo = item.unwrap().actions[0].on_click.clone();
        undo(window, cx);
    });
    let all = [first, second, offline];
    start.until("Undo brings it back", |start| start.recent() == all);
    assert_eq!(saved(), all);
    drop(readers);
}

/// The header keeps one row at 960 px, and "Clear" asks also when the system counts the press as
/// part of an earlier click.
#[gpui::test]
fn the_recent_header_is_one_row_and_clear_asks_at_any_click_count(cx: &mut TestAppContext) {
    let (mut start, readers) = start(cx);
    start.view.simulate_resize(gpui::size(px(960.), px(672.)));
    std::fs::remove_file(&start.files[1]).unwrap();
    start.view.update(|_, cx| retry_recent(cx));
    let draw = |start: &mut Start| {
        start.view.update(|window, cx| window.draw(cx).clear(cx));
    };
    start.until("the gone file is marked", |start| {
        draw(start);
        start
            .view
            .debug_bounds("recent-remove-unavailable")
            .is_some()
    });
    let middle =
        |start: &mut Start, name: &'static str| start.view.debug_bounds(name).unwrap().center().y;
    let remove = middle(&mut start, "recent-remove-unavailable");
    for name in ["recent-search-box", "clear-history"] {
        let apart = (middle(&mut start, name) - remove).abs();
        assert!(apart <= px(1.), "{name} is {apart:?} off the row");
    }

    let button = start.view.debug_bounds("recent-remove-unavailable");
    start
        .view
        .simulate_click(button.unwrap().center(), Modifiers::default());
    let kept = [start.files[0].clone()];
    start.until("the gone file leaves", |start| start.recent() == kept);
    draw(&mut start);
    let asks = |start: &Start| {
        start.view.read(|cx| {
            let workspace = workspaces(cx)[0].read(cx).unwrap();
            let viewer = workspace.agent_tabs().1[0].3.clone();
            viewer.read(cx).dialog_kind().is_some()
        })
    };
    let clear = start.view.debug_bounds("clear-history").unwrap().center();
    start.view.simulate_event(gpui::MouseDownEvent {
        position: clear,
        modifiers: Modifiers::default(),
        button: gpui::MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    start.view.simulate_event(gpui::MouseUpEvent {
        position: clear,
        modifiers: Modifiers::default(),
        button: gpui::MouseButton::Left,
        click_count: 2,
    });
    start.view.run_until_parked();
    assert!(asks(&start));
    drop(readers);
}

/// "Remove unavailable" and "Clear History" have matching height, never overlap the heading or
/// each other, stay inside the viewport, and Clear History never moves when "Remove unavailable"
/// disappears — across wide and narrow German and Dutch windows.
#[gpui::test]
fn recent_buttons_match_and_clear_history_never_moves_in_narrow_german_window(
    cx: &mut TestAppContext,
) {
    use crate::shell::{
        catalog,
        settings::{PreferenceEdit, Settings},
    };
    let (mut start, readers) = start(cx);

    let draw = |start: &mut Start| {
        start.view.update(|window, cx| window.draw(cx).clear(cx));
    };
    let overlaps = |a: gpui::Bounds<gpui::Pixels>, b: gpui::Bounds<gpui::Pixels>| {
        a.origin.x < b.right()
            && b.origin.x < a.right()
            && a.origin.y < b.bottom()
            && b.origin.y < a.bottom()
    };

    // Keep files[0] on disk and remove files[1] so "Remove unavailable" is active.
    std::fs::write(&start.files[0], b"%PDF-1.4\n").unwrap();
    let _ = std::fs::remove_file(&start.files[1]);

    for locale in ["de", "nl"] {
        start.view.update(|_, cx| {
            Settings::set_preference(PreferenceEdit::Locale(catalog::language(locale)), cx);
        });
        start.view.run_until_parked();

        for width in [
            400.0_f32, 460.0, 480.0, 540.0, 660.0, 820.0, 870.0, 960.0, 1150.0, 1160.0, 1280.0,
        ] {
            start.view.simulate_resize(gpui::size(px(width), px(672.)));
            start.view.update(|_, cx| retry_recent(cx));
            start.until(
                &format!("{locale} Remove unavailable appears at width {width}"),
                |start| {
                    draw(start);
                    start
                        .view
                        .debug_bounds("recent-remove-unavailable")
                        .is_some()
                },
            );

            let title_bounds = start.view.debug_bounds("recent-title").unwrap();
            let remove_bounds = start
                .view
                .debug_bounds("recent-remove-unavailable")
                .unwrap();
            let clear_before = start.view.debug_bounds("clear-history").unwrap();
            assert!(
                (remove_bounds.size.height - clear_before.size.height).abs() <= px(0.5),
                "at width {width} ({locale}): Remove unavailable ({:?}) and Clear History ({:?}) must have the same height",
                remove_bounds.size.height,
                clear_before.size.height
            );
            assert!(
                !overlaps(remove_bounds, clear_before),
                "at width {width} ({locale}): Remove unavailable ({remove_bounds:?}) overlaps Clear History ({clear_before:?})"
            );
            assert!(
                !overlaps(title_bounds, remove_bounds) && !overlaps(title_bounds, clear_before),
                "at width {width} ({locale}): heading ({title_bounds:?}) overlaps action buttons ({remove_bounds:?}, {clear_before:?})"
            );
            for (name, rect) in [
                ("recent-title", title_bounds),
                ("recent-remove-unavailable", remove_bounds),
                ("clear-history", clear_before),
            ] {
                assert!(
                    rect.origin.x >= px(-0.5) && rect.right() <= px(width + 0.5),
                    "at width {width} ({locale}): {name} ({rect:?}) overflows viewport"
                );
            }

            start
                .view
                .simulate_click(remove_bounds.center(), Modifiers::default());
            let kept = [start.files[0].clone()];
            start.until(
                &format!("unavailable file leaves at width {width} ({locale})"),
                |start| {
                    draw(start);
                    start.recent() == kept
                        && start
                            .view
                            .debug_bounds("recent-remove-unavailable")
                            .is_none()
                },
            );
            draw(&mut start);
            let clear_after = start.view.debug_bounds("clear-history").unwrap();
            assert!(
                (clear_before.origin.x - clear_after.origin.x).abs() <= px(0.5)
                    && (clear_before.origin.y - clear_after.origin.y).abs() <= px(0.5)
                    && (clear_before.size.width - clear_after.size.width).abs() <= px(0.5)
                    && (clear_before.size.height - clear_after.size.height).abs() <= px(0.5),
                "at width {width} ({locale}): Clear History moved when Remove unavailable disappeared: before={clear_before:?} after={clear_after:?}"
            );

            // Use Undo so its notice leaves too. Restoring the list directly leaves
            // the old notice over the controls when the window narrows again.
            let undo = start.view.debug_bounds("toast-action-undo").unwrap();
            start.view.simulate_click(undo.center(), Modifiers::none());
            start.until(
                &format!("removed entry restored after width {width} ({locale})"),
                |start| start.recent().len() == 2,
            );
        }
    }

    // A second file may disappear while the previous Undo offer is still up.
    start.view.simulate_resize(gpui::size(px(400.), px(672.)));
    for remaining in [1, 0] {
        if remaining == 0 {
            std::fs::remove_file(&start.files[0]).unwrap();
        }
        start.view.update(|_, cx| retry_recent(cx));
        start.until("another missing file", |start| {
            draw(start);
            start
                .view
                .debug_bounds("recent-remove-unavailable")
                .is_some()
        });
        let remove = start
            .view
            .debug_bounds("recent-remove-unavailable")
            .unwrap();
        if remaining == 0 {
            let notice = start.view.debug_bounds("toast-recent-restore").unwrap();
            assert!(
                !overlaps(remove, notice),
                "{remove:?} covered by {notice:?}"
            );
        }
        start
            .view
            .simulate_click(remove.center(), Modifiers::none());
        start.until("remove while Undo is visible", |start| {
            start.recent().len() == remaining
        });
    }
    drop(readers);
}
