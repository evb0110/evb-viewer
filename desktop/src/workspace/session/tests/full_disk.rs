//! Behaviour tests for finished OCR results and finished Combine PDFs when the app's data disk
//! is full (`StorageFull`): the job waits outside the drive lane and retries automatically until
//! space returns, another error occurs, or the user cancels / closes / quits.
use super::*;
use crate::{
    jobs,
    ocr::{
        chooser::Pages,
        run::{Candidate, Outline},
        session::{Outcome, Status},
    },
    pilot_edit::combine,
    store::drill::testing as drill,
    ui::ToastTone,
};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

const PAGE: crate::layout::PageBox = crate::layout::PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};

struct DrillGuard;

impl Drop for DrillGuard {
    fn drop(&mut self) {
        drill::clear();
    }
}

fn full_disk_on(point: &str) -> DrillGuard {
    drill::on(point, || Err(io::Error::from(io::ErrorKind::StorageFull)));
    DrillGuard
}

fn blank_pdf() -> Vec<u8> {
    crate::whiteboard::build_blank_pdf(1)
}

fn make_output_pdf(root: &Path, marker: &[u8]) -> jobs::Output {
    let output = jobs::Output::for_test(root);
    let mut pdf = blank_pdf();
    pdf.extend_from_slice(b"\n% ");
    pdf.extend_from_slice(marker);
    pdf.push(b'\n');
    std::fs::write(&output.path, pdf).unwrap();
    output
}

fn open_profile(root: &Path, cx: &mut gpui::TestAppContext) -> (Store, Options) {
    let store = Store::open(&root.join("store")).unwrap();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().store = Some(store.clone());
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        options
    });
    (store, options)
}

fn open_doc_window(
    path: &Path,
    store: &Store,
    options: &Options,
    cx: &mut gpui::TestAppContext,
) -> Entity<SharedDocument> {
    let revision = crate::engine::file_revision(path).unwrap();
    cx.update(|cx| {
        let mut edits = PilotEdit::new(path.to_path_buf(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let shared =
            cx.new(|cx| SharedDocument::new(path.to_path_buf(), revision, Some(edits), cx));
        register(&shared, cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf(path.to_path_buf(), PAGE);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options.clone(), vec![seed], None, cx);
        shared
    })
}

fn open_linked_view(
    path: &Path,
    shared: &Entity<SharedDocument>,
    options: &Options,
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf(path.to_path_buf(), PAGE);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options.clone(), vec![seed], None, cx);
    });
}

fn first_tab(cx: &mut gpui::TestAppContext) -> (WorkspaceHandle, String, Entity<Viewer>) {
    cx.read(|cx| {
        let handle = workspaces(cx)[0];
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        (handle, tabs[0].0.to_owned(), tabs[0].3.clone())
    })
}

fn close_first_tab(cx: &mut gpui::TestAppContext) {
    let (handle, tab_id, _) = first_tab(cx);
    let _ = handle.update(cx, |w, window, cx| w.close_tab(&tab_id, window, cx));
    cx.run_until_parked();
}

fn asking_window(cx: &mut gpui::TestAppContext) -> Option<WorkspaceHandle> {
    cx.read(|cx| {
        workspaces(cx).into_iter().find(|handle| {
            handle
                .read(cx)
                .unwrap()
                .agent_tabs()
                .1
                .iter()
                .any(|tab| tab.3.read(cx).dialog_kind() == Some("confirm-close"))
        })
    })
}

fn advance_full_disk_wait(cx: &mut gpui::TestAppContext) {
    for _ in 0..55 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for condition");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn ocr_waits_on_full_disk_then_adopts_without_second_run(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("full-disk-ocr-wait-adopt");
    let pdf = root.join("book.pdf");
    std::fs::write(&pdf, blank_pdf()).unwrap();
    let (store, options) = open_profile(&root, cx);
    let shared = open_doc_window(&pdf, &store, &options, cx);
    cx.run_until_parked();

    let output = make_output_pdf(&root, b"OCR_RECOGNIZED_MARKER");
    let candidate_path = output.path.clone();
    let candidate = Candidate { output };
    let basis =
        Arc::new(cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().ocr_basis().unwrap()));

    {
        let _full = full_disk_on("commit");
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
                doc.adopt_ocr_candidate(candidate, basis, Outline::default(), run, cx);
            });
        });
        cx.run_until_parked();

        let (handle, tab1_id, viewer) = first_tab(cx);
        let _ = handle.update(cx, |workspace, window, cx| {
            assert!(workspace.activate_tab(&tab1_id, window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(doc.ocr.active());
            assert_eq!(doc.ocr.status, Status::WaitingForSpace);
            assert!(doc.ocr.waiting_for_space());
            assert!(!doc.ocr.applying());
            assert!(doc.ocr.can_cancel());
            assert!(
                candidate_path.exists(),
                "candidate must remain on disk while waiting"
            );

            let strings = &cx
                .global::<crate::shell::settings::Settings>()
                .active
                .strings;
            let toast = viewer
                .read(cx)
                .ocr_toast(|_, _| {}, cx)
                .expect("waiting OCR toast");
            assert_eq!(toast.tone, ToastTone::Warning);
            assert!(toast.spinning);
            assert_eq!(
                toast.description.as_deref(),
                Some(strings.text("errors.disk.waitingForSpace"))
            );
            assert!(
                toast.actions.iter().any(|a| a.id == "ocr-status-cancel"),
                "Cancel button must be offered while waiting for space"
            );
            assert_eq!(
                viewer.read(cx).restart_state(cx),
                crate::viewport::RestartState::Busy,
                "update restart must wait while OCR is waiting for space"
            );
            assert_eq!(
                doc.pages_blocked(),
                Some("errors.disk.ocrWaitingForSpace"),
                "page operations must explain that OCR is waiting for disk space"
            );
            let agent = viewer.read(cx).agent_ocr_snapshot_for_test(cx);
            assert_eq!(agent["isRunning"], true);
            assert_eq!(agent["phase"], "waiting-for-space");
            assert_eq!(
                agent["phaseLabel"],
                strings.text("errors.disk.waitingForSpace")
            );
        });

        // Save and Save As stay refused while waiting, naming the waiting OCR and Cancel option.
        let rev = crate::engine::file_revision(&pdf).unwrap();
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let save_err = doc
                    .begin_save(
                        crate::workspace::document::FailedSave::Save,
                        &rev,
                        Arc::from([]),
                        cx,
                    )
                    .expect("save result")
                    .err()
                    .expect("Save must be refused while OCR waits for space");
                assert_eq!(
                    save_err.user_reason,
                    Some(crate::engine::UserReason::OcrWaitingForSpace)
                );
                assert_eq!(
                    crate::shell::catalog::NoticeText::from_error(&save_err, "fallback"),
                    crate::shell::catalog::NoticeText::Key("errors.disk.ocrWaitingForSpace")
                );
                let save_as_err = doc
                    .begin_save(
                        crate::workspace::document::FailedSave::SaveAs {
                            path: root.join("copy.pdf"),
                            fact: None,
                        },
                        &rev,
                        Arc::from([]),
                        cx,
                    )
                    .expect("save-as result")
                    .err()
                    .expect("Save As must be refused while OCR waits for space");
                assert_eq!(
                    save_as_err.user_reason,
                    Some(crate::engine::UserReason::OcrWaitingForSpace)
                );
            });
        });

        // A second OCR run is blocked while waiting.
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                assert_eq!(
                    doc.start_ocr(Pages::All { count: 1 }, cx).err(),
                    Some("errors.ocr.alreadyRunning")
                );
            });
        });

        // Closing the tab asks (not silently blocked, not silently closed); Escape keeps waiting.
        close_first_tab(cx);
        assert_eq!(
            cx.read(|cx| viewer.read(cx).dialog_kind()),
            Some("confirm-close")
        );
        cx.simulate_keystrokes(handle.window(), "escape");
        cx.run_until_parked();
        assert_eq!(cx.read(workspaces).len(), 1);
        assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space()));

        // Quitting also asks; Escape keeps the window open and waiting.
        cx.update(quit);
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| viewer.read(cx).dialog_kind()),
            Some("confirm-close")
        );
        cx.simulate_keystrokes(handle.window(), "escape");
        cx.run_until_parked();
        assert_eq!(cx.read(workspaces).len(), 1);
        assert!(candidate_path.exists());
    }

    // Space comes back: the waiting step adopts automatically without a second recognition.
    advance_full_disk_wait(cx);
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert!(matches!(
            doc.ocr.status,
            Status::Finished(Outcome::Applied { .. })
        ));
        assert!(!doc.ocr.waiting_for_space());
        assert!(!doc.ocr.active());
        let current = std::fs::read(&doc.edits.as_ref().unwrap().working().unwrap().path).unwrap();
        assert!(
            current
                .windows(b"OCR_RECOGNIZED_MARKER".len())
                .any(|w| w == b"OCR_RECOGNIZED_MARKER"),
            "adopted document must hold the finished OCR bytes"
        );
    });
    assert!(
        !candidate_path.exists(),
        "candidate scratch must be cleaned up on adoption"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[gpui::test]
fn ocr_cancel_while_waiting_stops_promptly_and_drops_candidate(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("full-disk-ocr-cancel");
    let pdf = root.join("book.pdf");
    std::fs::write(&pdf, blank_pdf()).unwrap();
    let (store, options) = open_profile(&root, cx);
    let shared = open_doc_window(&pdf, &store, &options, cx);
    cx.run_until_parked();

    let output = make_output_pdf(&root, b"OCR_CANCEL_MARKER");
    let candidate_path = output.path.clone();
    let candidate = Candidate { output };
    let basis =
        Arc::new(cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().ocr_basis().unwrap()));

    let _full = full_disk_on("commit");
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            doc.adopt_ocr_candidate(candidate, basis, Outline::default(), run, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space()));

    cx.update(|cx| {
        shared.update(cx, |doc, cx| doc.cancel_ocr(cx));
    });
    // One 100ms step is enough for Cancel to end the loop immediately.
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();

    cx.read(|cx| {
        let doc = shared.read(cx);
        assert_eq!(doc.ocr.status, Status::Finished(Outcome::Cancelled));
        assert!(!doc.ocr.waiting_for_space());
        assert!(!doc.ocr.active());
    });
    wait_until(|| !candidate_path.exists());

    let _ = std::fs::remove_dir_all(root);
}

#[gpui::test]
fn ocr_confirmed_quit_with_linked_views_stops_waiting_and_drops_candidate(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("full-disk-ocr-linked-quit");
    let pdf = root.join("book.pdf");
    std::fs::write(&pdf, blank_pdf()).unwrap();
    let (store, options) = open_profile(&root, cx);
    let shared = open_doc_window(&pdf, &store, &options, cx);
    open_linked_view(&pdf, &shared, &options, cx);
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 2);

    let output = make_output_pdf(&root, b"OCR_LINKED_QUIT_MARKER");
    let candidate_path = output.path.clone();
    let candidate = Candidate { output };
    let basis =
        Arc::new(cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().ocr_basis().unwrap()));

    let _full = full_disk_on("commit");
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            doc.adopt_ocr_candidate(candidate, basis, Outline::default(), run, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space()));

    // Closing one of the two linked views does not ask and keeps OCR waiting.
    close_first_tab(cx);
    assert!(asking_window(cx).is_none());
    assert_eq!(cx.read(|cx| shared.read(cx).views()), 1);
    assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space()));
    assert!(candidate_path.exists());

    // Open a second linked view again, then confirm whole-app Quit.
    open_linked_view(&pdf, &shared, &options, cx);
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| shared.read(cx).views()), 2);

    cx.update(quit);
    cx.run_until_parked();
    let asking = asking_window(cx).expect("Quit must ask while OCR waits for space");
    cx.simulate_keystrokes(asking.window(), "down enter");
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();

    assert_eq!(cx.read(workspaces).len(), 0);
    wait_until(|| !candidate_path.exists());

    let _ = std::fs::remove_dir_all(root);
}

#[gpui::test]
fn ocr_other_error_while_waiting_ends_as_on_main(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("full-disk-ocr-other-error");
    let pdf = root.join("book.pdf");
    std::fs::write(&pdf, blank_pdf()).unwrap();
    let (store, options) = open_profile(&root, cx);
    let shared = open_doc_window(&pdf, &store, &options, cx);
    cx.run_until_parked();

    // Case 1: non-disk-full store error (PermissionDenied) on retry ends as Outcome::Failed.
    let output1 = make_output_pdf(&root, b"OCR_PERM_MARKER");
    let path1 = output1.path.clone();
    let basis1 =
        Arc::new(cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().ocr_basis().unwrap()));
    {
        let _guard = DrillGuard;
        drill::on("commit", || {
            Err(io::Error::from(io::ErrorKind::StorageFull))
        });
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
                doc.adopt_ocr_candidate(
                    Candidate { output: output1 },
                    basis1,
                    Outline::default(),
                    run,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space()));

        drill::on("commit", || {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });
        advance_full_disk_wait(cx);
    }
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert!(matches!(
            doc.ocr.status,
            Status::Finished(Outcome::Failed { .. })
        ));
        assert!(!doc.ocr.waiting_for_space());
    });
    assert!(
        !path1.exists(),
        "candidate must be dropped on non-disk-full failure"
    );

    // Case 2: file changed externally while waiting ends as Outcome::FileChanged.
    let output2 = make_output_pdf(&root, b"OCR_FILE_CHANGED_MARKER");
    let path2 = output2.path.clone();
    let basis2 =
        Arc::new(cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().ocr_basis().unwrap()));
    {
        let _guard = full_disk_on("commit");
        cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
                doc.adopt_ocr_candidate(
                    Candidate { output: output2 },
                    basis2,
                    Outline::default(),
                    run,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space()));
    }
    let mut external = blank_pdf();
    external.extend_from_slice(b"\n% EXTERNAL_EDIT\n");
    std::fs::write(&pdf, external).unwrap();
    advance_full_disk_wait(cx);
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert_eq!(doc.ocr.status, Status::Finished(Outcome::FileChanged));
        assert!(!doc.ocr.waiting_for_space());
    });
    assert!(!path2.exists(), "candidate must be dropped on file-changed");

    let _ = std::fs::remove_dir_all(root);
}

#[gpui::test]
fn ocr_second_attempt_in_flight_blocks_close_quit_and_cancel_then_applies_once(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("full-disk-ocr-second-attempt");
    let pdf = root.join("book.pdf");
    std::fs::write(&pdf, blank_pdf()).unwrap();
    let (store, options) = open_profile(&root, cx);
    let shared = open_doc_window(&pdf, &store, &options, cx);
    cx.run_until_parked();

    let output = make_output_pdf(&root, b"OCR_SECOND_ATTEMPT_MARKER");
    let candidate_path = output.path.clone();
    let candidate = Candidate { output };
    let basis =
        Arc::new(cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().ocr_basis().unwrap()));
    let bytes_before = cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().bytes());
    let _lanes = crate::jobs::files::testing::Guard::new(4, Duration::from_secs(3600));

    let attempt = Arc::new(AtomicU8::new(0));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    cx.update(|cx| {
        shared.update(cx, |doc, _| {
            doc.set_adopt_test_hook(move || {
                let n = attempt.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    drill::on("commit", || {
                        Err(io::Error::from(io::ErrorKind::StorageFull))
                    });
                } else {
                    // `s2-revision-written` fires inside `document.mutate`, past `if stopped()`,
                    // while holding the store directory lock.
                    let entered_tx = entered_tx.clone();
                    let release_rx = release_rx.clone();
                    drill::on("s2-revision-written", move || {
                        let _ = entered_tx.send(());
                        let _ = release_rx.lock().unwrap().recv();
                        Ok(())
                    });
                }
            });
        });
    });

    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            doc.adopt_ocr_candidate(candidate, basis, Outline::default(), run, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cx.read(|cx| shared.read(cx).ocr.waiting_for_space()) {
        assert!(
            Instant::now() < deadline,
            "first attempt did not enter wait"
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    // Space is back: advance past the 5s wait so the second attempt enters `mutate`.
    let mut entered = false;
    for _ in 0..55 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        if entered_rx.try_recv().is_ok() {
            entered = true;
            break;
        }
    }
    if !entered {
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("second attempt must enter commit");
    }
    // Confirm the second worker is holding the store directory lock at `commit`.
    let (_, _, viewer) = first_tab(cx);
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert_eq!(doc.ocr.status, Status::Applying);
        assert!(doc.ocr.applying());
        assert!(!doc.ocr.waiting_for_space());
        assert!(!doc.ocr.can_cancel());
        let strings = &cx
            .global::<crate::shell::settings::Settings>()
            .active
            .strings;
        let toast = viewer
            .read(cx)
            .ocr_toast(|_, _| {}, cx)
            .expect("applying OCR toast");
        assert_eq!(toast.tone, ToastTone::Info);
        assert_eq!(
            toast.description.as_deref(),
            Some(strings.text("ocr.progressStage.applying"))
        );
        assert!(
            !toast.actions.iter().any(|a| a.id == "ocr-status-cancel"),
            "Cancel must not be offered while the second attempt is committing"
        );
    });

    // Close and Quit are both blocked while the second attempt commits (window thread does not hang).
    close_first_tab(cx);
    assert_eq!(cx.read(workspaces).len(), 1);
    assert_eq!(cx.read(|cx| shared.read(cx).views()), 1);
    assert!(asking_window(cx).is_none());

    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 1);
    assert!(!cx.read(is_quitting));
    assert!(asking_window(cx).is_none());

    // Even a programmatic Cancel during the live commit must not discard a committed result.
    cx.update(|cx| shared.update(cx, |doc, cx| doc.cancel_ocr(cx)));
    cx.run_until_parked();

    // Release the second attempt: result is applied exactly once.
    release_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while cx.read(|cx| shared.read(cx).ocr.active()) {
        assert!(Instant::now() < deadline, "second attempt did not settle");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert!(matches!(
            doc.ocr.status,
            Status::Finished(Outcome::Applied { .. })
        ));
        let edits = doc.edits.as_ref().unwrap();
        assert_eq!(edits.bytes(), bytes_before + 1, "must be applied once");
        let current = std::fs::read(&edits.working().unwrap().path).unwrap();
        assert!(
            current
                .windows(b"OCR_SECOND_ATTEMPT_MARKER".len())
                .any(|w| w == b"OCR_SECOND_ATTEMPT_MARKER")
        );
    });
    assert!(!candidate_path.exists());

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn only_positively_known_app_disk_full_triggers_wait() {
    use crate::engine::{Error, UserReason};
    use crate::shell::catalog::is_app_disk_full;
    use std::path::PathBuf;

    assert!(is_app_disk_full(
        &Error::new("app-disk-full", "full")
            .with_reason(UserReason::AppDiskFull(PathBuf::from("s")))
    ));
    assert!(is_app_disk_full(&Error::new("app-disk-full", "full")));
    assert!(!is_app_disk_full(
        &Error::new("temporary-disk-full", "full")
            .with_reason(UserReason::TemporaryDiskFull(PathBuf::from("t")))
    ));
    assert!(!is_app_disk_full(&Error::new("disk-full", "full")));
    assert!(!is_app_disk_full(&Error::new(
        "temporary-disk-full",
        "full"
    )));
}

#[gpui::test]
fn ocr_retry_on_local_working_copy_finishes_behind_taken_folder_places(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("full-disk-ocr-local-lane");
    let pdf = root.join("book.pdf");
    let seed_pdf = root.join("seed.pdf");
    std::fs::write(&pdf, blank_pdf()).unwrap();
    std::fs::write(&seed_pdf, blank_pdf()).unwrap();
    let (store, options) = open_profile(&root, cx);
    let shared = open_doc_window(&pdf, &store, &options, cx);
    cx.run_until_parked();

    // Give the document a local working copy in the store so `basis.file_revision.is_none()`.
    let rev = crate::engine::file_revision(&pdf).unwrap();
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let edits = doc.edits.clone().unwrap();
            let initial = edits.ocr_basis().unwrap();
            let adopted = edits
                .adopt_ocr(&initial, &rev, &seed_pdf, &Default::default(), &|| false)
                .unwrap();
            doc.bytes_committed(adopted, cx);
        });
    });
    let basis =
        Arc::new(cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().ocr_basis().unwrap()));
    assert!(
        basis.file_revision.is_none(),
        "working copy must live in the local store"
    );

    let mut lanes = crate::jobs::files::testing::Guard::new(4, Duration::from_secs(3600));
    let fail = Arc::new(AtomicU8::new(1));
    let worker_fail = fail.clone();
    cx.update(|cx| {
        shared.update(cx, |doc, _| {
            doc.set_adopt_test_hook(move || {
                let worker_fail = worker_fail.clone();
                drill::on("commit", move || {
                    if worker_fail.load(Ordering::SeqCst) == 1 {
                        Err(io::Error::from(io::ErrorKind::StorageFull))
                    } else {
                        Ok(())
                    }
                });
            });
        });
    });

    let output = make_output_pdf(&root, b"OCR_LOCAL_LANE_MARKER");
    let candidate_path = output.path.clone();
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            doc.adopt_ocr_candidate(Candidate { output }, basis, Outline::default(), run, cx);
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cx.read(|cx| shared.read(cx).ocr.waiting_for_space()) {
        assert!(Instant::now() < deadline, "did not enter wait");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    // Take all three folder places on the document's folder, then restore disk space.
    for n in 1..=3 {
        lanes.hold(root.join(format!("held-{n}.pdf")));
    }
    fail.store(0, Ordering::SeqCst);
    for _ in 0..55 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        if !cx.read(|cx| shared.read(cx).ocr.active()) {
            break;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while cx.read(|cx| shared.read(cx).ocr.active()) {
        assert!(
            Instant::now() < deadline,
            "local store retry must finish on doc.lane() despite taken folder places"
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    cx.read(|cx| {
        assert!(matches!(
            shared.read(cx).ocr.status,
            Status::Finished(Outcome::Applied { .. })
        ));
    });
    assert!(!candidate_path.exists());
    drop(lanes);
    let _ = std::fs::remove_dir_all(root);
}

#[gpui::test]
fn ocr_cancel_of_queued_adoption_ends_run_frees_candidate_and_never_runs_later(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("full-disk-ocr-queued-cancel");
    let pdf = root.join("book.pdf");
    std::fs::write(&pdf, blank_pdf()).unwrap();
    let (store, options) = open_profile(&root, cx);
    let shared = open_doc_window(&pdf, &store, &options, cx);
    cx.run_until_parked();

    let basis =
        Arc::new(cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().ocr_basis().unwrap()));
    assert!(
        basis.file_revision.is_some(),
        "unedited file checks destination folder on adoption"
    );
    let bytes_before = cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().bytes());

    let mut lanes = crate::jobs::files::testing::Guard::new(4, Duration::from_secs(3600));
    let fail = Arc::new(AtomicU8::new(1));
    let worker_fail = fail.clone();
    cx.update(|cx| {
        shared.update(cx, |doc, _| {
            doc.set_adopt_test_hook(move || {
                let worker_fail = worker_fail.clone();
                drill::on("commit", move || {
                    if worker_fail.load(Ordering::SeqCst) == 1 {
                        Err(io::Error::from(io::ErrorKind::StorageFull))
                    } else {
                        Ok(())
                    }
                });
            });
        });
    });

    // Attempt 1 fails with full app disk and enters WaitingForSpace.
    let output = make_output_pdf(&root, b"OCR_QUEUED_CANCEL_MARKER");
    let candidate_path = output.path.clone();
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            doc.adopt_ocr_candidate(
                Candidate { output },
                basis.clone(),
                Outline::default(),
                run,
                cx,
            );
        });
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cx.read(|cx| shared.read(cx).ocr.waiting_for_space()) {
        assert!(Instant::now() < deadline, "did not enter wait");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }

    // Occupy all folder places on the document's folder, then let the retry queue behind them.
    for n in 1..=3 {
        lanes.hold(root.join(format!("silent-{n}.pdf")));
    }
    fail.store(0, Ordering::SeqCst);
    for _ in 0..55 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        if cx.read(|cx| shared.read(cx).ocr_adopt_queued()) {
            break;
        }
    }
    let (_, _, viewer) = first_tab(cx);
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert!(
            doc.ocr_adopt_queued(),
            "retry must be queued on taken folder places"
        );
        assert!(!doc.ocr_writing());
        let toast = viewer
            .read(cx)
            .ocr_toast(|_, _| {}, cx)
            .expect("queued OCR toast");
        assert!(
            toast.actions.iter().any(|a| a.id == "ocr-status-cancel"),
            "Cancel must remain available while adoption is only queued"
        );
    });

    // Cancel while queued: ends the run immediately and frees the candidate BEFORE places release.
    cx.update(|cx| shared.update(cx, |doc, cx| doc.cancel_ocr(cx)));
    cx.run_until_parked();
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert_eq!(doc.ocr.status, Status::Finished(Outcome::Cancelled));
        assert!(!doc.ocr.active());
        assert!(!doc.ocr_adopt_queued());
    });
    wait_until(|| !candidate_path.exists());

    // A second OCR is not blocked by the cancelled queued run.
    cx.update(|cx| {
        shared.update(cx, |doc, _| {
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            assert!(doc.ocr.active());
            doc.ocr.end(&run, Outcome::Cancelled);
        });
    });

    // Releasing the held folder places must NEVER run the cancelled adoption later.
    lanes.release();
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert_eq!(doc.ocr.status, Status::Finished(Outcome::Cancelled));
        assert_eq!(
            doc.edits.as_ref().unwrap().bytes(),
            bytes_before,
            "cancelled queued adoption must never commit after places free up"
        );
    });

    // Part 2: Confirmed Quit while queued also cancels immediately and drops candidate before release.
    for n in 1..=3 {
        lanes.hold(root.join(format!("silent-quit-{n}.pdf")));
    }
    let output2 = make_output_pdf(&root, b"OCR_QUEUED_QUIT_MARKER");
    let candidate_path2 = output2.path.clone();
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            doc.adopt_ocr_candidate(
                Candidate { output: output2 },
                basis,
                Outline::default(),
                run,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| shared.read(cx).ocr_adopt_queued()));

    cx.update(quit);
    cx.run_until_parked();
    let asking = asking_window(cx).expect("Quit must ask while adoption is queued");
    cx.simulate_keystrokes(asking.window(), "down enter");
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 0);
    wait_until(|| !candidate_path2.exists());

    lanes.release();
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    let _ = std::fs::remove_dir_all(root);
}

#[gpui::test]
fn ocr_close_atomically_revokes_queued_adoption_after_answers_and_blocks_if_worker_won(
    cx: &mut gpui::TestAppContext,
) {
    use crate::workspace::close::{Changes, Confirmations, Decision, Scope};

    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("full-disk-ocr-close-race");
    let pdf = root.join("book.pdf");
    let pdf2 = root.join("second.pdf");
    std::fs::write(&pdf, blank_pdf()).unwrap();
    std::fs::write(&pdf2, blank_pdf()).unwrap();
    let (store, options) = open_profile(&root, cx);

    // Open one window with two tabs so we can test both Scope::Tab and multi-tab Scope::Window.
    let (shared, second_doc) = cx.update(|cx| {
        let rev1 = crate::engine::file_revision(&pdf).unwrap();
        let mut edits1 = PilotEdit::new(pdf.clone(), Some(store.clone()));
        edits1.import(vec![], &rev1).unwrap();
        let doc1 = cx.new(|cx| SharedDocument::new(pdf.clone(), rev1, Some(edits1), cx));
        register(&doc1, cx);
        let opened1 = cx.global::<Session>().readers.inert_pdf(pdf.clone(), PAGE);
        let mut seed1 = Seed::opened(Ok(opened1));
        seed1.tab.shared = Some(doc1.clone());

        let rev2 = crate::engine::file_revision(&pdf2).unwrap();
        let mut edits2 = PilotEdit::new(pdf2.clone(), Some(store.clone()));
        edits2.import(vec![], &rev2).unwrap();
        let doc2 = cx.new(|cx| SharedDocument::new(pdf2.clone(), rev2, Some(edits2), cx));
        register(&doc2, cx);
        let opened2 = cx.global::<Session>().readers.inert_pdf(pdf2.clone(), PAGE);
        let mut seed2 = Seed::opened(Ok(opened2));
        seed2.tab.shared = Some(doc2.clone());

        window::open(options.clone(), vec![seed1, seed2], None, cx);
        (doc1, doc2)
    });
    cx.run_until_parked();

    let (handle, tab1_id, viewer) = first_tab(cx);
    let _ = handle.update(cx, |workspace, window, cx| {
        assert!(workspace.activate_tab(&tab1_id, window, cx));
    });
    cx.run_until_parked();
    let basis =
        Arc::new(cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().ocr_basis().unwrap()));
    let bytes_before = cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().bytes());

    let jobs_of = |doc: &Entity<SharedDocument>, cx: &gpui::TestAppContext| {
        cx.read(|cx| {
            doc.read(cx)
                .running_jobs()
                .into_iter()
                .map(|(job, _)| job)
                .collect::<Vec<_>>()
        })
    };

    let mut lanes = crate::jobs::files::testing::Guard::new(4, Duration::from_secs(3600));

    // --- Part 1: Scope::Tab does not revoke to show a question, but revokes atomically before Ready ---
    for n in 1..=3 {
        lanes.hold(root.join(format!("race-tab-{n}.pdf")));
    }
    let output1 = make_output_pdf(&root, b"OCR_CLOSE_RACE_TAB");
    let candidate_path1 = output1.path.clone();
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            doc.adopt_ocr_candidate(
                Candidate { output: output1 },
                basis.clone(),
                Outline::default(),
                run,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| shared.read(cx).ocr_adopt_queued()));

    // First pass with empty answers: must Prompt and must NOT revoke the queued adoption.
    let first = handle
        .update(cx, |_, window, cx| {
            viewer.update(cx, |v, cx| {
                v.may_close(Scope::Tab, false, &Confirmations::default(), window, cx)
            })
        })
        .unwrap();
    assert_eq!(first, Decision::Prompted);
    cx.run_until_parked();
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert!(
            doc.ocr_adopt_queued(),
            "prompting must never revoke queued OCR"
        );
        assert!(candidate_path1.exists());
    });
    // Cancel the dialog with Escape; OCR stays queued.
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| viewer.read(cx).dialog_kind()), None);
    assert!(cx.read(|cx| shared.read(cx).ocr_adopt_queued()));

    // Final pass with confirmed answers: must atomically revoke BEFORE returning Ready.
    let mut answers1 = Confirmations::default();
    answers1.record(&Changes {
        jobs: jobs_of(&shared, cx),
        ..Default::default()
    });
    let ready = handle
        .update(cx, |_, window, cx| {
            viewer.update(cx, |v, cx| {
                v.may_close(Scope::Tab, false, &answers1, window, cx)
            })
        })
        .unwrap();
    assert_eq!(ready, Decision::Ready);

    // Release the held folder lane BEFORE detach: the revoked entry must NEVER run or commit!
    lanes.release();
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert_eq!(doc.ocr.status, Status::Finished(Outcome::Cancelled));
        assert!(!doc.ocr_adopt_queued());
        assert_eq!(
            doc.edits.as_ref().unwrap().bytes(),
            bytes_before,
            "releasing lane between final check and detach must never commit revoked OCR"
        );
    });
    wait_until(|| !candidate_path1.exists());

    // --- Part 2: Scope::Window with 2 tabs revokes ONLY after ALL tabs' questions are answered ---
    // Put an active OCR run on Tab 2 so Scope::Window must ask about Tab 2 too.
    let tab2_run = cx.update(|cx| {
        second_doc.update(cx, |doc, _| doc.admit_ocr_for_test(Pages::All { count: 1 }))
    });
    for n in 1..=3 {
        lanes.hold(root.join(format!("race-win-{n}.pdf")));
    }
    let output2 = make_output_pdf(&root, b"OCR_CLOSE_RACE_WIN");
    let candidate_path2 = output2.path.clone();
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            doc.adopt_ocr_candidate(
                Candidate { output: output2 },
                basis.clone(),
                Outline::default(),
                run,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| shared.read(cx).ocr_adopt_queued()));

    // Answers cover Tab 1's OCR, but NOT Tab 2 -> must Prompt and NOT revoke Tab 1!
    let mut partial_answers = Confirmations::default();
    partial_answers.record(&Changes {
        jobs: jobs_of(&shared, cx),
        ..Default::default()
    });
    let partial = handle
        .update(cx, |workspace, window, cx| {
            workspace.prepare_close(Scope::Window, &partial_answers, window, cx)
        })
        .unwrap();
    assert_eq!(partial, Decision::Prompted);
    cx.run_until_parked();
    assert!(
        cx.read(|cx| shared.read(cx).ocr_adopt_queued()),
        "window close must not revoke Tab 1 while Tab 2 still needs a question"
    );
    assert!(candidate_path2.exists());

    // Cancel Tab 2's prompt with Escape, then supply answers covering BOTH tabs -> revokes Tab 1 before Ready!
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    let mut full_answers = partial_answers;
    full_answers.record(&Changes {
        jobs: jobs_of(&second_doc, cx),
        ..Default::default()
    });
    let win_ready = handle
        .update(cx, |workspace, window, cx| {
            workspace.prepare_close(Scope::Window, &full_answers, window, cx)
        })
        .unwrap();
    assert_eq!(win_ready, Decision::Ready);

    // Release lane BEFORE finish_close: revoked Tab 1 OCR must never commit.
    lanes.release();
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert_eq!(doc.ocr.status, Status::Finished(Outcome::Cancelled));
        assert_eq!(doc.edits.as_ref().unwrap().bytes(), bytes_before);
    });
    wait_until(|| !candidate_path2.exists());
    cx.update(|cx| {
        second_doc.update(cx, |doc, _| doc.ocr.end(&tab2_run, Outcome::Cancelled));
    });

    // --- Part 2b: Scope::Quit does not revoke during prepare_close, revokes atomically in settle_quit_preservation ---
    for n in 1..=3 {
        lanes.hold(root.join(format!("race-quit-{n}.pdf")));
    }
    let output_quit = make_output_pdf(&root, b"OCR_CLOSE_RACE_QUIT");
    let candidate_path_quit = output_quit.path.clone();
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            doc.adopt_ocr_candidate(
                Candidate {
                    output: output_quit,
                },
                basis.clone(),
                Outline::default(),
                run,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| shared.read(cx).ocr_adopt_queued()));

    let mut quit_answers = Confirmations::default();
    quit_answers.record(&Changes {
        jobs: jobs_of(&shared, cx),
        ..Default::default()
    });
    let quit_pre = handle
        .update(cx, |workspace, window, cx| {
            workspace.prepare_close(Scope::Quit, &quit_answers, window, cx)
        })
        .unwrap();
    assert_eq!(quit_pre, Decision::Ready);
    assert!(
        cx.read(|cx| shared.read(cx).ocr_adopt_queued()),
        "Quit prepare_close must not revoke OCR before preservation settles"
    );
    let quit_settled = cx.update(|cx| {
        cx.global_mut::<Session>().quitting = Some(Quitting {
            attempt: 1,
            answers: quit_answers,
            allow_unpreserved: false,
            preserving: true,
            work_written: true,
            windowless: false,
            ended: false,
        });
        settle_quit_preservation(1, true, false, cx)
    });
    assert!(matches!(
        quit_settled,
        crate::application::shutdown::QuitPreserve::Ready { clean: true }
    ));
    cx.update(|cx| {
        cx.global_mut::<Session>().quitting = None;
    });

    // Release lane BEFORE finish_quit: revoked OCR must never commit.
    lanes.release();
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert_eq!(doc.ocr.status, Status::Finished(Outcome::Cancelled));
        assert_eq!(doc.edits.as_ref().unwrap().bytes(), bytes_before);
    });
    wait_until(|| !candidate_path_quit.exists());

    // --- Part 3: Worker wins admission before final check -> Blocked, commit lands, next close asks ---
    let (enter_tx, enter_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let enter_tx = Arc::new(std::sync::Mutex::new(Some(enter_tx)));
    let release_rx = Arc::new(std::sync::Mutex::new(Some(release_rx)));
    cx.update(|cx| {
        shared.update(cx, |doc, _| {
            doc.set_adopt_test_hook(move || {
                let enter_tx = enter_tx.clone();
                let release_rx = release_rx.clone();
                drill::on("s2-revision-written", move || {
                    if let Some(tx) = enter_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release_rx.lock().unwrap().take() {
                        let _ = rx.recv_timeout(Duration::from_secs(10));
                    }
                    Ok(())
                });
            });
        });
    });

    for n in 1..=3 {
        lanes.hold(root.join(format!("race-won-{n}.pdf")));
    }
    let output3 = make_output_pdf(&root, b"OCR_CLOSE_RACE_WORKER_WON");
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let run = doc.admit_ocr_for_test(Pages::All { count: 1 });
            doc.adopt_ocr_candidate(
                Candidate { output: output3 },
                basis,
                Outline::default(),
                run,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| shared.read(cx).ocr_adopt_queued()));

    // User already answered the initial question for run3, then the folder lane unblocks and the
    // worker claims admission BEFORE the final close check runs.
    let run3_jobs = jobs_of(&shared, cx);
    let mut answers3 = Confirmations::default();
    answers3.record(&Changes {
        jobs: run3_jobs.clone(),
        ..Default::default()
    });
    let mut quit_answers3 = Confirmations::default();
    quit_answers3.record(&Changes {
        jobs: run3_jobs,
        ..Default::default()
    });
    lanes.release();
    enter_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker must claim queued adoption and reach s2-revision-written");

    // Final close check must see worker won -> Decision::Blocked, OCR NOT cancelled.
    let blocked = handle
        .update(cx, |_, window, cx| {
            viewer.update(cx, |v, cx| {
                v.may_close(Scope::Tab, false, &answers3, window, cx)
            })
        })
        .unwrap();
    assert_eq!(
        blocked,
        Decision::Blocked,
        "once worker won admission, close must stay blocked under normal Applying rule"
    );
    let quit_reconfirm = cx.update(|cx| {
        cx.global_mut::<Session>().quitting = Some(Quitting {
            attempt: 2,
            answers: quit_answers3,
            allow_unpreserved: false,
            preserving: true,
            work_written: true,
            windowless: false,
            ended: false,
        });
        settle_quit_preservation(2, true, false, cx)
    });
    assert!(
        matches!(
            quit_reconfirm,
            crate::application::shutdown::QuitPreserve::Reconfirm
        ),
        "once worker won admission, Quit must stay blocked too"
    );
    assert!(cx.read(|cx| shared.read(cx).ocr.applying()));

    // Release the live commit; it finishes and commits once.
    let _ = release_tx.send(());
    let deadline = Instant::now() + Duration::from_secs(5);
    while cx.read(|cx| shared.read(cx).ocr.active()) {
        assert!(Instant::now() < deadline, "live OCR commit did not settle");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert!(matches!(
            doc.ocr.status,
            Status::Finished(Outcome::Applied { .. })
        ));
        assert!(doc.edits.as_ref().unwrap().dirty());
    });

    // Now closing again asks about the newly committed unsaved document rather than discarding it.
    let reask = handle
        .update(cx, |_, window, cx| {
            viewer.update(cx, |v, cx| {
                v.may_close(Scope::Tab, false, &answers3, window, cx)
            })
        })
        .unwrap();
    assert_eq!(
        reask,
        Decision::Prompted,
        "after a raced commit finishes, closing must ask again about the committed document"
    );

    drop(lanes);
    let _ = std::fs::remove_dir_all(root);
}

fn open_combine_window(
    options: &Options,
    cx: &mut gpui::TestAppContext,
) -> (WorkspaceHandle, Entity<Viewer>) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        window::open(options.clone(), vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let (handle, tab1_id, viewer) = first_tab(cx);
    let _ = handle.update(cx, |workspace, window, cx| {
        assert!(workspace.activate_tab(&tab1_id, window, cx));
    });
    cx.run_until_parked();
    let _ = handle.update(cx, |_, window, cx| {
        viewer.update(cx, |v, cx| v.open_combine_page(window, cx));
    });
    cx.run_until_parked();
    (handle, viewer)
}

fn wait_for_combine_waiting(viewer: &Entity<Viewer>, cx: &mut gpui::TestAppContext) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cx.read(|cx| viewer.read(cx).combine_waiting_for_space()) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for combine full-disk notice"
        );
        cx.executor().advance_clock(Duration::from_millis(120));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_combine_done(viewer: &Entity<Viewer>, cx: &mut gpui::TestAppContext) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while cx.read(|cx| viewer.read(cx).combine_running()) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for combine to finish"
        );
        cx.executor().advance_clock(Duration::from_millis(120));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn combine_waits_on_full_disk_then_opens_without_second_combine(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("full-disk-combine-wait-open");
    let (_store, options) = open_profile(&root, cx);
    let (handle, viewer) = open_combine_window(&options, cx);

    let output = make_output_pdf(&root, b"COMBINED_PDF_MARKER");
    let scratch_path = output.path.clone();
    let combined = combine::Combined {
        output,
        pages: 2,
        losses: Vec::new(),
    };
    // 1 = StorageFull, 0 = Ok
    let mode = Arc::new(AtomicU8::new(1));
    let worker_mode = mode.clone();
    cx.update(|cx| {
        viewer.update(cx, |viewer, cx| {
            viewer.run_combine_store_for_test(
                combined,
                root.join("Combined.pdf"),
                move || {
                    drill::on("commit", move || match worker_mode.load(Ordering::SeqCst) {
                        1 => Err(io::Error::from(io::ErrorKind::StorageFull)),
                        _ => Ok(()),
                    });
                },
                cx,
            );
        });
    });

    wait_for_combine_waiting(&viewer, cx);
    cx.read(|cx| {
        let strings = &cx
            .global::<crate::shell::settings::Settings>()
            .active
            .strings;
        assert!(viewer.read(cx).combine_running());
        assert_eq!(
            viewer.read(cx).combine_progress_line(cx).as_deref(),
            Some(strings.text("errors.disk.waitingForSpace"))
        );
        assert_eq!(
            viewer.read(cx).restart_state(cx),
            crate::viewport::RestartState::Busy
        );
        assert!(
            scratch_path.exists(),
            "combined PDF must stay on disk while waiting"
        );
    });

    // Closing the tab asks; Escape keeps it waiting.
    close_first_tab(cx);
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    assert!(cx.read(|cx| viewer.read(cx).combine_waiting_for_space()));

    // Quitting asks; Escape keeps it waiting.
    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    assert!(cx.read(|cx| viewer.read(cx).combine_waiting_for_space()));

    // Disk space returns: opens the combined PDF automatically without re-combining.
    mode.store(0, Ordering::SeqCst);
    wait_for_combine_done(&viewer, cx);

    let shared = cx.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .active_viewer()
            .expect("active viewer")
            .read(cx)
            .shared()
            .cloned()
            .expect("combined document must be open")
    });
    cx.read(|cx| {
        let current = std::fs::read(
            &shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .working()
                .unwrap()
                .path,
        )
        .unwrap();
        assert!(
            current
                .windows(b"COMBINED_PDF_MARKER".len())
                .any(|w| w == b"COMBINED_PDF_MARKER"),
            "opened combined document must hold the finished combined PDF bytes"
        );
    });
    wait_until(|| !scratch_path.exists());

    let _ = std::fs::remove_dir_all(root);
}

#[gpui::test]
fn combine_cancel_and_confirmed_quit_while_waiting_drop_scratch(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("full-disk-combine-cancel-quit");
    let (_store, options) = open_profile(&root, cx);
    let (_handle, viewer) = open_combine_window(&options, cx);

    // Part A: Cancel stops immediately and drops scratch on the worker.
    let output1 = make_output_pdf(&root, b"COMBINED_CANCEL_MARKER");
    let path1 = output1.path.clone();
    cx.update(|cx| {
        viewer.update(cx, |viewer, cx| {
            viewer.run_combine_store_for_test(
                combine::Combined {
                    output: output1,
                    pages: 2,
                    losses: Vec::new(),
                },
                root.join("Combined-1.pdf"),
                || {
                    drill::on("commit", || {
                        Err(io::Error::from(io::ErrorKind::StorageFull))
                    });
                },
                cx,
            );
        });
    });
    wait_for_combine_waiting(&viewer, cx);
    cx.update(|cx| viewer.update(cx, |v, cx| v.combine_cancel_for_test(cx)));
    cx.run_until_parked();
    assert!(!cx.read(|cx| viewer.read(cx).combine_running()));
    wait_until(|| !path1.exists());

    // Part B: Confirmed Quit closes the window and drops scratch on the worker.
    let output2 = make_output_pdf(&root, b"COMBINED_QUIT_MARKER");
    let path2 = output2.path.clone();
    cx.update(|cx| {
        viewer.update(cx, |viewer, cx| {
            viewer.run_combine_store_for_test(
                combine::Combined {
                    output: output2,
                    pages: 2,
                    losses: Vec::new(),
                },
                root.join("Combined-2.pdf"),
                || {
                    drill::on("commit", || {
                        Err(io::Error::from(io::ErrorKind::StorageFull))
                    });
                },
                cx,
            );
        });
    });
    wait_for_combine_waiting(&viewer, cx);
    cx.update(quit);
    cx.run_until_parked();
    let asking = asking_window(cx).expect("Quit must ask while Combine waits for space");
    cx.simulate_keystrokes(asking.window(), "down enter");
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 0);
    wait_until(|| !path2.exists());

    let _ = std::fs::remove_dir_all(root);
}

#[gpui::test]
fn combine_other_error_while_waiting_ends_as_on_main(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("full-disk-combine-other-error");
    let (_store, options) = open_profile(&root, cx);
    let (_handle, viewer) = open_combine_window(&options, cx);

    let output = make_output_pdf(&root, b"COMBINED_ERR_MARKER");
    let scratch_path = output.path.clone();
    // 1 = StorageFull, 2 = PermissionDenied
    let mode = Arc::new(AtomicU8::new(1));
    let worker_mode = mode.clone();
    cx.update(|cx| {
        viewer.update(cx, |viewer, cx| {
            viewer.run_combine_store_for_test(
                combine::Combined {
                    output,
                    pages: 2,
                    losses: Vec::new(),
                },
                root.join("Combined-err.pdf"),
                move || {
                    drill::on("commit", move || match worker_mode.load(Ordering::SeqCst) {
                        1 => Err(io::Error::from(io::ErrorKind::StorageFull)),
                        _ => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
                    });
                },
                cx,
            );
        });
    });
    wait_for_combine_waiting(&viewer, cx);
    mode.store(2, Ordering::SeqCst);
    wait_for_combine_done(&viewer, cx);

    cx.read(|cx| {
        assert!(!viewer.read(cx).combine_running());
        assert!(
            viewer.read(cx).combine_toast("t1", &viewer, cx).is_some(),
            "ordinary failure notice must appear after a non-disk-full error"
        );
    });
    wait_until(|| !scratch_path.exists());

    let _ = std::fs::remove_dir_all(root);
}
