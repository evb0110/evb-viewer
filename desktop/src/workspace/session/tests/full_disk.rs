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

        let (handle, _, viewer) = first_tab(cx);
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert!(doc.ocr.active());
            assert_eq!(doc.ocr.status, Status::Applying);
            assert!(doc.ocr.waiting_for_space);
            assert!(!doc.ocr.applying_now());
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
        assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space));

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
        assert!(!doc.ocr.waiting_for_space);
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
    assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space));

    cx.update(|cx| {
        shared.update(cx, |doc, cx| doc.cancel_ocr(cx));
    });
    // One 100ms step is enough for Cancel to end the loop immediately.
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();

    cx.read(|cx| {
        let doc = shared.read(cx);
        assert_eq!(doc.ocr.status, Status::Finished(Outcome::Cancelled));
        assert!(!doc.ocr.waiting_for_space);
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
    assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space));

    // Closing one of the two linked views does not ask and keeps OCR waiting.
    close_first_tab(cx);
    assert!(asking_window(cx).is_none());
    assert_eq!(cx.read(|cx| shared.read(cx).views()), 1);
    assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space));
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
        assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space));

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
        assert!(!doc.ocr.waiting_for_space);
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
        assert!(cx.read(|cx| shared.read(cx).ocr.waiting_for_space));
    }
    let mut external = blank_pdf();
    external.extend_from_slice(b"\n% EXTERNAL_EDIT\n");
    std::fs::write(&pdf, external).unwrap();
    advance_full_disk_wait(cx);
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert_eq!(doc.ocr.status, Status::Finished(Outcome::FileChanged));
        assert!(!doc.ocr.waiting_for_space);
    });
    assert!(!path2.exists(), "candidate must be dropped on file-changed");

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
    let (handle, _, viewer) = first_tab(cx);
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
