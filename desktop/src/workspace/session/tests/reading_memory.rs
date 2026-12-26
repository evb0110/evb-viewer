//! Behavioral tests for reading memory (issue #3611): normal-quit last-session
//! offer on Start, non-blocking probes for slow/unmounted drives, identity checks
//! for replaced/shorter files, cold background tabs, multi-window reopen,
//! Clear History / single removal / setting-off privacy, and verified Recent Files
//! reading progress lines.
use super::*;
use crate::{
    layout::PageBox,
    shell::{
        commands::Action,
        settings::{PreferenceEdit, Settings},
    },
    viewport::Zoom,
    workspace::{
        last_session::{
            FILE as LAST_SESSION_FILE, LastPane, LastSession, LastTab, LastTabIdentity, LastWindow,
        },
        layout::Node as LayoutNode,
        recent::{self, Availability, ReadingView},
    },
};
use gpui::{TestAppContext, VisualTestContext, px, size};
use std::{
    collections::HashSet,
    sync::{Arc, mpsc as std_mpsc},
    time::Duration,
};

const PAGE: PageBox = PageBox {
    view_box: [0.0, 0.0, 612.0, 792.0],
    rotation: 0,
    user_unit: 1.0,
};

fn write_pdf(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("%PDF-1.4\n%{name}\n%%EOF\n")).unwrap();
    path
}

fn last_tab_for(
    tab_id: &str,
    pane_id: &str,
    path: PathBuf,
    page: usize,
    zoom: f64,
    page_count: Option<usize>,
) -> LastTab {
    let identity = crate::store::witness::path_fact(&path)
        .ok()
        .flatten()
        .map(|fact| LastTabIdentity::from_witness(&fact, page_count));
    LastTab {
        tab_id: tab_id.into(),
        pane_id: pane_id.into(),
        file_name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path,
        current_page: page,
        zoom,
        zoom_mode: if (zoom - 1.0).abs() < 0.001 {
            "fit-width".into()
        } else {
            "custom".into()
        },
        continuous_scroll: true,
        view_mode: "single".into(),
        view_rotation: 0,
        anchor: None,
        page_count: identity.as_ref().and_then(|id| id.page_count),
        source_size: identity.as_ref().and_then(|id| id.source_size),
        source_modified_at_ms: identity.as_ref().and_then(|id| id.source_modified_at_ms),
        source_witness: identity.and_then(|id| id.source_witness),
    }
}

fn setup_profile_with_options(
    profile: Option<PathBuf>,
    file_arg: Option<PathBuf>,
    cx: &mut App,
) -> Options {
    crate::field::install(cx);
    cx.set_global(Settings::load(profile.as_deref()));
    crate::ui::install(cx);
    crate::application::install_test_workspace(cx);
    crate::assistant::runtime::install_with(None, true, vec![], cx);
    let options = Options {
        pilot: false,
        file: file_arg,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: Duration::ZERO,
        edits: None,
        memory: None,
    };
    let store = profile
        .as_deref()
        .map(|dir| Store::open(&dir.join("store")).unwrap());
    let recent = Recent::load(profile.as_deref(), false).unwrap();
    install(profile, store, recent, options.clone(), (1000., 760.), cx);
    crate::shell::install(cx);
    options
}

fn setup_profile(profile: Option<PathBuf>, cx: &mut App) -> Options {
    setup_profile_with_options(profile, None, cx)
}

fn sync_history(cx: &mut TestAppContext) {
    let rx = cx.read(sync_history_for_test);
    cx.run_until_parked();
    let _ = futures::executor::block_on(rx);
    cx.run_until_parked();
}

/// Waits for `reopen_last_session`'s dedicated OS probe threads and follow-up tab opens to finish.
fn wait_reopen_settled(cx: &mut TestAppContext) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if !cx.read(reopening_last_session) {
            break;
        }
        std::thread::yield_now();
    }
    assert!(
        !cx.read(reopening_last_session),
        "reopen_last_session stayed stuck in probing state"
    );
    cx.run_until_parked();
    sync_history(cx);
}

fn draw_a11y(handle: WorkspaceHandle, cx: &mut TestAppContext) -> serde_json::Value {
    let mut visual = VisualTestContext::from_window(handle.window(), cx);
    visual.simulate_accessibility_activation();
    visual.run_until_parked();
    let nodes = visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        crate::ui::a11y_nodes(window)
    });
    serde_json::to_value(nodes).unwrap()
}

fn a11y_has_label(nodes: &serde_json::Value, needle: &str) -> bool {
    nodes.as_object().is_some_and(|map| {
        map.values().any(|node| {
            node["aria"]["label"]
                .as_str()
                .is_some_and(|label| label.contains(needle))
                || node["aria"]["value"]
                    .as_str()
                    .is_some_and(|value| value.contains(needle))
        })
    })
}

fn clean_quit(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.global_mut::<Session>().quitting = Some(Quitting {
            attempt: 1,
            answers: Confirmations::default(),
            allow_unpreserved: false,
            preserving: true,
            work_written: true,
            windowless: false,
            ended: false,
        });
        finish_quit(true, cx);
    });
    sync_history(cx);
}

#[gpui::test]
fn normal_quit_offers_last_session_on_start_and_reopens_panes_pages_and_zoom(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let alpha = write_pdf(&docs, "alpha.pdf");
    let beta = write_pdf(&docs, "beta.pdf");

    // 1. Session 1: open alpha.pdf and split beta.pdf into a second pane, at distinct pages & zooms.
    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep_a = readers.inert_pdf_pages(alpha.clone(), vec![PAGE; 8]);
    let _keep_b = readers.inert_pdf_pages(beta.clone(), vec![PAGE; 10]);

    cx.update(|cx| {
        let opened_a = Opened::open(alpha.clone(), None, readers.clone(), None).unwrap();
        window::open(options.clone(), vec![Seed::opened(Ok(opened_a))], None, cx);
    });
    cx.run_until_parked();

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let _ = handle.update(cx, |workspace, window, cx| {
        let pane_a = workspace.agent_tabs().1[0].1.to_owned();
        let viewer_a = workspace.agent_tabs().1[0].3.clone();
        viewer_a.update(cx, |v, cx| {
            v.commit_open_for_test(cx);
            v.jump_and_zoom_for_test(3, Zoom::Manual(1.25));
        });
        let pane_b = workspace
            .split_open_files_for_test(
                &pane_a,
                crate::workspace::layout::Direction::Right,
                Vec::new(),
                window,
                cx,
            )
            .expect("second pane");
        assert_ne!(pane_a, pane_b);
        let opened_b = Opened::open(beta.clone(), None, readers.clone(), None).unwrap();
        workspace.open_document(opened_b, false, false, Some(&pane_b), window, cx);
    });
    cx.run_until_parked();
    let _ = handle.update(cx, |workspace, _, cx| {
        for (_, _, _, viewer) in workspace.agent_tabs().1 {
            if viewer.read(cx).title(cx) == "beta.pdf" {
                viewer.update(cx, |v, cx| {
                    v.commit_open_for_test(cx);
                    v.jump_and_zoom_for_test(6, Zoom::Manual(1.5));
                });
            }
        }
    });
    cx.run_until_parked();

    // 2. Normal quit writes last-session.json (with source identity) and keeps crash checkpoints empty.
    clean_quit(cx);
    assert!(profile.join(LAST_SESSION_FILE).exists());
    let saved_session = LastSession::load(Some(&profile)).expect("saved last-session.json");
    assert_eq!(saved_session.document_count(), 2);
    assert_eq!(saved_session.windows.len(), 1);
    assert_eq!(saved_session.windows[0].panes.len(), 2);
    let saved_alpha = saved_session.windows[0]
        .tabs
        .iter()
        .find(|tab| tab.file_name == "alpha.pdf")
        .expect("saved alpha.pdf");
    assert_eq!(saved_alpha.current_page, 3);
    assert_eq!(saved_alpha.page_count, Some(8));
    assert!(saved_alpha.source_witness.is_some());
    assert!((saved_alpha.zoom - 1.25).abs() < 0.01);
    let saved_beta = saved_session.windows[0]
        .tabs
        .iter()
        .find(|tab| tab.file_name == "beta.pdf")
        .expect("saved beta.pdf");
    assert_eq!(saved_beta.current_page, 6);
    assert_eq!(saved_beta.page_count, Some(10));
    assert!(saved_beta.source_witness.is_some());
    assert!((saved_beta.zoom - 1.5).abs() < 0.01);
    let store_workspaces = profile.join("store").join("workspaces");
    let checkpoint_count = std::fs::read_dir(&store_workspaces)
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(
        checkpoint_count, 0,
        "normal quit must retire crash checkpoints and use last-session.json instead"
    );

    // 3. Session 2: fresh Start page shows "Last time: 2 documents", names, and Reopen.
    let options2 = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers2 = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep_a2 = readers2.inert_pdf_pages(alpha.clone(), vec![PAGE; 8]);
    let _keep_b2 = readers2.inert_pdf_pages(beta.clone(), vec![PAGE; 10]);

    cx.update(|cx| {
        window::open(options2.clone(), vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    sync_history(cx);
    assert!(cx.read(has_last_session));

    let start_handle = cx.read(|cx| workspaces(cx)[0]);
    let nodes = draw_a11y(start_handle, cx);
    assert!(
        a11y_has_label(&nodes, "Last time: 2 documents"),
        "expected Start offer title in a11y tree: {nodes}"
    );
    assert!(
        a11y_has_label(&nodes, "Reopen: Last time: 2 documents"),
        "expected Reopen button in a11y tree: {nodes}"
    );

    // 4. Clicking Reopen restores both panes, pages, and zooms, without "Opened at page N",
    //    and clears the Start row & file once opened.
    let _ = start_handle.update(cx, |workspace, window, cx| {
        workspace.reopen_last_session(window, cx);
    });
    wait_reopen_settled(cx);

    assert!(!cx.read(has_last_session));
    assert!(!profile.join(LAST_SESSION_FILE).exists());

    #[derive(Debug)]
    struct RestoredTab {
        pane: String,
        title: String,
        page: Option<u64>,
        zoom: Option<f64>,
        reopened_page: Option<usize>,
    }

    let restored: Vec<RestoredTab> = cx.read(|cx| {
        let workspace = start_handle.read(cx).unwrap();
        workspace
            .agent_tabs()
            .1
            .into_iter()
            .map(|(tab_id, pane_id, _, viewer)| {
                let v = viewer.read(cx);
                let state = v.checkpoint_tab(tab_id, pane_id, cx);
                RestoredTab {
                    pane: pane_id.to_owned(),
                    title: v.title(cx),
                    page: state.current_page,
                    zoom: state.zoom,
                    reopened_page: v.reopened_page_for_test(),
                }
            })
            .collect()
    });
    assert_eq!(restored.len(), 2);
    let panes: HashSet<&str> = restored.iter().map(|row| row.pane.as_str()).collect();
    assert_eq!(panes.len(), 2, "split panes must be restored");
    let find = |name: &str| {
        restored
            .iter()
            .find(|row| row.title == name)
            .unwrap_or_else(|| panic!("missing restored tab {name}: {restored:?}"))
    };
    let alpha_row = find("alpha.pdf");
    assert_eq!(alpha_row.page, Some(3));
    assert!((alpha_row.zoom.unwrap() - 1.25).abs() < 0.01);
    assert_eq!(
        alpha_row.reopened_page, None,
        "session reopen must not show quiet page line"
    );

    let beta_row = find("beta.pdf");
    assert_eq!(beta_row.page, Some(6));
    assert!((beta_row.zoom.unwrap() - 1.5).abs() < 0.01);
    assert_eq!(
        beta_row.reopened_page, None,
        "session reopen must not show quiet page line"
    );
}

#[gpui::test]
fn reopen_last_session_skips_missing_files_and_names_them(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let present = write_pdf(&docs, "kept.pdf");
    let gone_one = docs.join("missing-one.pdf");
    let gone_two = docs.join("missing-two.pdf");

    let saved = LastSession::from_windows(vec![LastWindow {
        layout: LayoutNode::leaf("pane-1"),
        panes: vec![LastPane {
            pane_id: "pane-1".into(),
            tab_ids: vec!["t1".into(), "t2".into()],
            active_tab_id: Some("t1".into()),
        }],
        active_pane_id: Some("pane-1".into()),
        tabs: vec![
            last_tab_for("t1", "pane-1", present.clone(), 4, 1.1, Some(6)),
            last_tab_for("t2", "pane-1", gone_one.clone(), 2, 1.0, Some(6)),
        ],
    }])
    .unwrap();
    LastSession::save(&profile, Some(&saved)).unwrap();

    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep = readers.inert_pdf_pages(present.clone(), vec![PAGE; 6]);
    cx.update(|cx| window::open(options.clone(), vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    sync_history(cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let _ = handle.update(cx, |workspace, window, cx| {
        workspace.reopen_last_session(window, cx);
    });
    wait_reopen_settled(cx);

    let (titles, notices) = cx.read(|cx| {
        let workspace = handle.read(cx).unwrap();
        let titles: Vec<String> = workspace
            .agent_tabs()
            .1
            .into_iter()
            .map(|(_, _, _, viewer)| viewer.read(cx).title(cx))
            .collect();
        (titles, workspace.notice_texts_for_test())
    });
    assert_eq!(titles, vec!["kept.pdf"]);
    assert!(
        notices
            .iter()
            .any(|text| text.contains("missing-one.pdf") && text.contains("no longer exists")),
        "expected tabs.reopenMissingFile notice, got: {notices:?}"
    );

    assert_eq!(
        cx.read(last_session).unwrap().document_paths(),
        vec![gone_one.clone()]
    );

    // Two missing files use the plural closed-tab missing message and leave Start open.
    let two_missing = LastSession::from_windows(vec![LastWindow {
        layout: LayoutNode::leaf("pane-1"),
        panes: vec![LastPane {
            pane_id: "pane-1".into(),
            tab_ids: vec!["t1".into(), "t2".into()],
            active_tab_id: Some("t1".into()),
        }],
        active_pane_id: Some("pane-1".into()),
        tabs: vec![
            last_tab_for("t1", "pane-1", gone_one, 2, 1.0, Some(6)),
            last_tab_for("t2", "pane-1", gone_two, 3, 1.0, Some(6)),
        ],
    }])
    .unwrap();
    cx.update(|cx| save_last_session(Some(two_missing), cx));
    sync_history(cx);
    let _ = handle.update(cx, |workspace, window, cx| {
        workspace.reopen_last_session(window, cx);
    });
    wait_reopen_settled(cx);
    let notices = cx.read(|cx| handle.read(cx).unwrap().notice_texts_for_test());
    assert!(
        notices
            .iter()
            .any(|text| text.contains("missing-one.pdf, missing-two.pdf")),
        "expected tabs.reopenMissingFiles notice, got: {notices:?}"
    );
}

#[gpui::test]
fn reopen_last_session_does_not_wait_for_hung_or_unmounted_drive_and_keeps_unopened_files(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let local = write_pdf(&docs, "local.pdf");
    let away = recent::tests::absent_volume().join("away.pdf");
    let hung = docs.join("hung-share.pdf");
    std::fs::write(&hung, b"%PDF-1.4\n%%EOF\n").unwrap();

    let saved = LastSession::from_windows(vec![LastWindow {
        layout: LayoutNode::leaf("pane-1"),
        panes: vec![LastPane {
            pane_id: "pane-1".into(),
            tab_ids: vec!["t1".into(), "t2".into(), "t3".into()],
            active_tab_id: Some("t1".into()),
        }],
        active_pane_id: Some("pane-1".into()),
        tabs: vec![
            last_tab_for("t1", "pane-1", local.clone(), 3, 1.2, Some(8)),
            last_tab_for("t2", "pane-1", away.clone(), 4, 1.0, Some(8)),
            last_tab_for("t3", "pane-1", hung.clone(), 5, 1.0, Some(8)),
        ],
    }])
    .unwrap();
    LastSession::save(&profile, Some(&saved)).unwrap();

    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep_local = readers.inert_pdf_pages(local.clone(), vec![PAGE; 8]);
    cx.update(|cx| window::open(options.clone(), vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    sync_history(cx);

    let (local_done_tx, local_done_rx) = std_mpsc::channel();
    let (hung_started_tx, hung_started_rx) = std_mpsc::channel();
    let (release_hung_tx, release_hung_rx) = std_mpsc::channel::<()>();
    let release_hung_rx = Arc::new(std::sync::Mutex::new(release_hung_rx));
    let local_path = local.clone();
    let hung_path = hung.clone();
    window::set_last_session_probe_for_test(Some(Arc::new(move |path: &Path| {
        if path == hung_path {
            let _ = hung_started_tx.send(());
            let _ = release_hung_rx.lock().unwrap().recv();
            Availability::Unreachable
        } else {
            let found = recent::reopen_availability(path);
            if path == local_path {
                let _ = local_done_tx.send(found);
            }
            found
        }
    })));

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let _ = handle.update(cx, |workspace, window, cx| {
        workspace.reopen_last_session(window, cx);
    });
    assert_eq!(
        local_done_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        Availability::Present
    );
    hung_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("hung probe started");

    // The reader must start before the layout deadline, even with the share blocked.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while readers.holders(&local) < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "local file waited for another drive"
        );
        cx.run_until_parked();
        std::thread::yield_now();
    }
    // Advance only to the short probe cap while the hung network drive is STILL blocked.
    cx.executor().advance_clock(window::REOPEN_PROBE_LIMIT);
    cx.run_until_parked();
    sync_history(cx);

    assert!(
        !cx.read(reopening_last_session),
        "reopen must finish probing at REOPEN_PROBE_LIMIT instead of hanging forever"
    );
    let (titles, notices) = cx.read(|cx| {
        let workspace = handle.read(cx).unwrap();
        let titles: Vec<String> = workspace
            .agent_tabs()
            .1
            .into_iter()
            .map(|(_, _, _, viewer)| viewer.read(cx).title(cx))
            .collect();
        (titles, workspace.notice_texts_for_test())
    });
    assert_eq!(
        titles,
        vec!["local.pdf"],
        "local file must open immediately while hung drive is still blocked"
    );
    assert!(
        notices
            .iter()
            .all(|text| !text.contains("away.pdf") && !text.contains("hung-share.pdf")),
        "unmounted/hung files must not be reported as permanently deleted: {notices:?}"
    );
    // Simulate local.pdf finishing paint (commit_open): must NOT wipe out away.pdf/hung.pdf!
    let _ = handle.update(cx, |workspace, _, cx| {
        workspace.agent_tabs().1[0]
            .3
            .update(cx, |v, cx| v.commit_open_for_test(cx));
    });
    cx.run_until_parked();
    sync_history(cx);

    let remaining_mem = cx
        .read(last_session)
        .expect("unresolved files must stay in Start offer");
    let remaining_paths: HashSet<PathBuf> = remaining_mem.document_paths().into_iter().collect();
    assert!(!remaining_paths.contains(&local));
    assert!(remaining_paths.contains(&away));
    assert!(remaining_paths.contains(&hung));
    let remaining_disk = LastSession::load(Some(&profile)).expect("last-session.json kept on disk");
    let disk_paths: HashSet<PathBuf> = remaining_disk.document_paths().into_iter().collect();
    assert_eq!(disk_paths, remaining_paths);

    // A second clean quit must not lose the unresolved drives.
    clean_quit(cx);
    let saved = LastSession::load(Some(&profile)).unwrap().document_paths();
    assert!(saved.contains(&away) && saved.contains(&hung));
    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep_local = readers.inert_pdf_pages(local.clone(), vec![PAGE; 8]);

    // Unblock hung probe thread and clear test hook cleanly.
    let _ = release_hung_tx.send(());
    window::set_last_session_probe_for_test(None);

    // Part 2: A file that passes the probe as Present, yet fails Opened::open (empty 0-byte PDF),
    // must remain in the offer until it opens or is dismissed — both for hot and cold tabs.
    let broken_hot = docs.join("broken-hot.pdf");
    std::fs::write(&broken_hot, b"").unwrap();
    let broken_cold = docs.join("broken-cold.pdf");
    std::fs::write(&broken_cold, b"").unwrap();
    let ok_hot = write_pdf(&docs, "ok-hot.pdf");
    let _keep_ok = readers.inert_pdf_pages(ok_hot.clone(), vec![PAGE; 4]);

    let fail_hot_session = LastSession::from_windows(vec![LastWindow {
        layout: LayoutNode::leaf("pane-1"),
        panes: vec![LastPane {
            pane_id: "pane-1".into(),
            tab_ids: vec!["t1".into()],
            active_tab_id: Some("t1".into()),
        }],
        active_pane_id: Some("pane-1".into()),
        tabs: vec![last_tab_for(
            "t1",
            "pane-1",
            broken_hot.clone(),
            2,
            1.0,
            Some(5),
        )],
    }])
    .unwrap();
    cx.update(|cx| {
        for h in workspaces(cx) {
            let _ = h.update(cx, |_, window, _| window.remove_window());
        }
        save_last_session(Some(fail_hot_session), cx);
        window::open(options.clone(), vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    sync_history(cx);

    let handle2 = cx.read(|cx| workspaces(cx)[0]);
    let _ = handle2.update(cx, |workspace, window, cx| {
        workspace.reopen_last_session(window, cx);
    });
    wait_reopen_settled(cx);

    let after_hot_fail = cx
        .read(last_session)
        .expect("hot file that failed Opened::open must remain in offer");
    assert_eq!(after_hot_fail.document_paths(), vec![broken_hot.clone()]);
    assert_eq!(
        LastSession::load(Some(&profile))
            .expect("retained on disk")
            .document_paths(),
        vec![broken_hot]
    );

    // Cold background tab that fails when the reader later selects it must return to the offer.
    let fail_cold_session = LastSession::from_windows(vec![LastWindow {
        layout: LayoutNode::leaf("pane-1"),
        panes: vec![LastPane {
            pane_id: "pane-1".into(),
            tab_ids: vec!["t1".into(), "t2".into()],
            active_tab_id: Some("t1".into()),
        }],
        active_pane_id: Some("pane-1".into()),
        tabs: vec![
            last_tab_for("t1", "pane-1", ok_hot.clone(), 2, 1.0, Some(4)),
            last_tab_for("t2", "pane-1", broken_cold.clone(), 3, 1.0, Some(6)),
        ],
    }])
    .unwrap();
    cx.update(|cx| {
        for h in workspaces(cx) {
            let _ = h.update(cx, |_, window, _| window.remove_window());
        }
        save_last_session(Some(fail_cold_session), cx);
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    sync_history(cx);

    let handle3 = cx.read(|cx| workspaces(cx)[0]);
    let _ = handle3.update(cx, |workspace, window, cx| {
        workspace.reopen_last_session(window, cx);
    });
    wait_reopen_settled(cx);

    let cold_id = cx.read(|cx| {
        handle3
            .read(cx)
            .unwrap()
            .agent_tabs()
            .1
            .into_iter()
            .find(|(_, _, _, v)| v.read(cx).is_cold())
            .map(|(id, _, _, _)| id.to_owned())
            .expect("broken-cold.pdf must start cold")
    });
    let _ = handle3.update(cx, |workspace, window, cx| {
        workspace.activate(&cold_id, window, cx);
    });
    cx.run_until_parked();
    sync_history(cx);

    let after_cold_fail = cx
        .read(last_session)
        .expect("cold file that failed on wake must return to offer");
    assert_eq!(after_cold_fail.document_paths(), vec![broken_cold.clone()]);
    assert_eq!(
        LastSession::load(Some(&profile))
            .expect("retained on disk")
            .document_paths(),
        vec![broken_cold]
    );
}

#[gpui::test]
fn reopen_last_session_falls_back_to_page_one_for_replaced_or_shorter_file(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let active_pdf = write_pdf(&docs, "report.pdf");
    let bg_pdf = write_pdf(&docs, "appendix.pdf");

    // Session 1: save active_pdf at page 7/10 zoom 1.5 and bg_pdf at page 8/10 zoom 1.4.
    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep_active = readers.inert_pdf_pages(active_pdf.clone(), vec![PAGE; 10]);
    let _keep_bg = readers.inert_pdf_pages(bg_pdf.clone(), vec![PAGE; 10]);

    cx.update(|cx| {
        let opened_a = Opened::open(active_pdf.clone(), None, readers.clone(), None).unwrap();
        let opened_b = Opened::open(bg_pdf.clone(), None, readers.clone(), None).unwrap();
        window::open(
            options.clone(),
            vec![Seed::opened(Ok(opened_a)), Seed::opened(Ok(opened_b))],
            None,
            cx,
        );
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let _ = handle.update(cx, |workspace, window, cx| {
        let mut active_id = None;
        for (tab_id, _, _, viewer) in workspace.agent_tabs().1 {
            let title = viewer.read(cx).title(cx);
            if title == "report.pdf" {
                active_id = Some(tab_id.to_owned());
                viewer.update(cx, |v, cx| {
                    v.commit_open_for_test(cx);
                    v.jump_and_zoom_for_test(7, Zoom::Manual(1.5));
                });
            } else if title == "appendix.pdf" {
                viewer.update(cx, |v, cx| {
                    v.commit_open_for_test(cx);
                    v.jump_and_zoom_for_test(8, Zoom::Manual(1.4));
                });
            }
        }
        workspace.activate(&active_id.unwrap(), window, cx);
    });
    cx.run_until_parked();
    clean_quit(cx);

    // Replace BOTH files on disk with shorter, different documents between sessions.
    std::fs::write(&active_pdf, b"%PDF-1.4\n%replaced-shorter-report\n%%EOF\n").unwrap();
    std::fs::write(&bg_pdf, b"%PDF-1.4\n%replaced-shorter-appendix\n%%EOF\n").unwrap();

    let options2 = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers2 = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep_active2 = readers2.inert_pdf_pages(active_pdf.clone(), vec![PAGE; 4]);
    let _keep_bg2 = readers2.inert_pdf_pages(bg_pdf.clone(), vec![PAGE; 4]);
    cx.update(|cx| window::open(options2, vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    sync_history(cx);

    let handle2 = cx.read(|cx| workspaces(cx)[0]);
    let _ = handle2.update(cx, |workspace, window, cx| {
        workspace.reopen_last_session(window, cx);
    });
    wait_reopen_settled(cx);

    let (active_page, active_zoom, bg_id) = cx.read(|cx| {
        let workspace = handle2.read(cx).unwrap();
        let mut active_page = None;
        let mut active_zoom = None;
        let mut bg_id = None;
        for (tab_id, pane_id, _, viewer) in workspace.agent_tabs().1 {
            let v = viewer.read(cx);
            if v.title(cx) == "report.pdf" {
                assert!(!v.is_cold());
                let state = v.checkpoint_tab(tab_id, pane_id, cx);
                active_page = state.current_page;
                active_zoom = state.zoom;
            } else if v.title(cx) == "appendix.pdf" {
                assert!(v.is_cold(), "background tab must remain cold until chosen");
                bg_id = Some(tab_id.to_owned());
            }
        }
        (active_page, active_zoom, bg_id.unwrap())
    });
    assert_eq!(
        active_page,
        Some(1),
        "replaced/shorter active file must reopen at page 1, not clamped to page 4"
    );
    assert!(
        active_zoom.is_none_or(|z| (z - 1.5).abs() > 0.05),
        "replaced/shorter file must drop stale zoom 1.5, got {active_zoom:?}"
    );

    // Waking the replaced background tab must also fall back to page 1.
    let _ = handle2.update(cx, |workspace, window, cx| {
        workspace.activate(&bg_id, window, cx);
    });
    cx.run_until_parked();
    let (bg_page, bg_zoom) = cx.read(|cx| {
        let workspace = handle2.read(cx).unwrap();
        let (_, pane_id, _, viewer) = workspace
            .agent_tabs()
            .1
            .into_iter()
            .find(|(id, _, _, _)| **id == bg_id)
            .unwrap();
        let v = viewer.read(cx);
        assert!(!v.is_cold());
        let state = v.checkpoint_tab(&bg_id, pane_id, cx);
        (state.current_page, state.zoom)
    });
    assert_eq!(
        bg_page,
        Some(1),
        "replaced/shorter cold background tab must wake at page 1, not page 4"
    );
    assert!(
        bg_zoom.is_none_or(|z| (z - 1.4).abs() > 0.05),
        "replaced/shorter cold tab must drop stale zoom 1.4, got {bg_zoom:?}"
    );
}

#[gpui::test]
fn reopen_last_session_keeps_background_tabs_cold_until_chosen_and_reopens_multiple_windows(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let front = write_pdf(&docs, "front.pdf");
    let behind = write_pdf(&docs, "behind.pdf");
    let second_win = write_pdf(&docs, "second-window.pdf");

    // Session 1: two windows (Window 1 has front.pdf active + behind.pdf background;
    // Window 2 has second-window.pdf).
    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep_f = readers.inert_pdf_pages(front.clone(), vec![PAGE; 8]);
    let _keep_b = readers.inert_pdf_pages(behind.clone(), vec![PAGE; 8]);
    let _keep_w2 = readers.inert_pdf_pages(second_win.clone(), vec![PAGE; 8]);

    cx.update(|cx| {
        let open_f = Opened::open(front.clone(), None, readers.clone(), None).unwrap();
        let open_b = Opened::open(behind.clone(), None, readers.clone(), None).unwrap();
        let open_w2 = Opened::open(second_win.clone(), None, readers.clone(), None).unwrap();
        window::open(
            options.clone(),
            vec![Seed::opened(Ok(open_f)), Seed::opened(Ok(open_b))],
            None,
            cx,
        );
        window::open(options.clone(), vec![Seed::opened(Ok(open_w2))], None, cx);
    });
    cx.run_until_parked();
    let wins = cx.read(workspaces);
    assert_eq!(wins.len(), 2);

    let _ = wins[0].update(cx, |workspace, window, cx| {
        let mut front_id = None;
        for (tab_id, _, _, viewer) in workspace.agent_tabs().1 {
            let title = viewer.read(cx).title(cx);
            if title == "front.pdf" {
                front_id = Some(tab_id.to_owned());
                viewer.update(cx, |v, cx| {
                    v.commit_open_for_test(cx);
                    v.jump_and_zoom_for_test(3, Zoom::Manual(1.2));
                });
            } else if title == "behind.pdf" {
                viewer.update(cx, |v, cx| {
                    v.commit_open_for_test(cx);
                    v.jump_and_zoom_for_test(5, Zoom::Manual(1.3));
                });
            }
        }
        workspace.activate(&front_id.unwrap(), window, cx);
    });
    let _ = wins[1].update(cx, |workspace, _, cx| {
        workspace.agent_tabs().1[0].3.update(cx, |v, cx| {
            v.commit_open_for_test(cx);
            v.jump_and_zoom_for_test(4, Zoom::Manual(1.1));
        });
    });
    cx.run_until_parked();
    clean_quit(cx);

    let saved = LastSession::load(Some(&profile)).expect("multi-window last-session.json");
    assert_eq!(saved.windows.len(), 2);
    assert_eq!(saved.document_count(), 3);

    // Session 2: reopen from blank Start window.
    let options2 = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers2 = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep_f2 = readers2.inert_pdf_pages(front.clone(), vec![PAGE; 8]);
    let _keep_b2 = readers2.inert_pdf_pages(behind.clone(), vec![PAGE; 8]);
    let _keep_w2_2 = readers2.inert_pdf_pages(second_win.clone(), vec![PAGE; 8]);
    let baseline_behind_holders = readers2.holders(&behind);
    cx.update(|cx| window::open(options2, vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    sync_history(cx);

    let start_handle = cx.read(|cx| workspaces(cx)[0]);
    let _ = start_handle.update(cx, |workspace, window, cx| {
        workspace.reopen_last_session(window, cx);
    });
    wait_reopen_settled(cx);

    let reopened_wins = cx.read(workspaces);
    assert_eq!(reopened_wins.len(), 2, "both saved windows must reopen");
    assert_eq!(
        readers2.holders(&behind),
        baseline_behind_holders,
        "background tab behind.pdf must NOT be opened until chosen"
    );

    let mut behind_tab = None;
    let mut saw_front = false;
    let mut saw_second_win = false;
    cx.read(|cx| {
        for handle in &reopened_wins {
            let workspace = handle.read(cx).unwrap();
            for (tab_id, pane_id, _, viewer) in workspace.agent_tabs().1 {
                let v = viewer.read(cx);
                let title = v.title(cx);
                let state = v.checkpoint_tab(tab_id, pane_id, cx);
                match title.as_str() {
                    "front.pdf" => {
                        assert!(!v.is_cold());
                        assert_eq!(state.current_page, Some(3));
                        saw_front = true;
                    }
                    "behind.pdf" => {
                        assert!(
                            v.is_cold(),
                            "background tab must stay cold before selection"
                        );
                        behind_tab = Some((*handle, tab_id.to_owned()));
                    }
                    "second-window.pdf" => {
                        assert!(!v.is_cold());
                        assert_eq!(state.current_page, Some(4));
                        saw_second_win = true;
                    }
                    other => panic!("unexpected tab {other}"),
                }
            }
        }
    });
    assert!(saw_front && saw_second_win);
    let (behind_win, behind_id) = behind_tab.expect("behind.pdf tab");

    // Choosing behind.pdf loads it on demand and restores page 5.
    let _ = behind_win.update(cx, |workspace, window, cx| {
        workspace.activate(&behind_id, window, cx);
    });
    cx.run_until_parked();
    assert!(
        readers2.holders(&behind) > baseline_behind_holders,
        "choosing behind.pdf must open its document on demand"
    );
    let woken_page = cx.read(|cx| {
        let workspace = behind_win.read(cx).unwrap();
        let (_, pane_id, _, viewer) = workspace
            .agent_tabs()
            .1
            .into_iter()
            .find(|(id, _, _, _)| **id == behind_id)
            .unwrap();
        let v = viewer.read(cx);
        assert!(!v.is_cold());
        v.checkpoint_tab(&behind_id, pane_id, cx).current_page
    });
    assert_eq!(woken_page, Some(5));
}

#[gpui::test]
fn last_session_offer_is_dismissed_by_other_open_clear_history_empty_quit_and_no_profile(
    cx: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let doc_a = write_pdf(&docs, "a.pdf");
    let doc_b = write_pdf(&docs, "b.pdf");

    let one_doc = |path: &Path| {
        LastSession::from_windows(vec![LastWindow {
            layout: LayoutNode::leaf("pane-1"),
            panes: vec![LastPane {
                pane_id: "pane-1".into(),
                tab_ids: vec!["t1".into()],
                active_tab_id: Some("t1".into()),
            }],
            active_pane_id: Some("pane-1".into()),
            tabs: vec![last_tab_for(
                "t1",
                "pane-1",
                path.to_path_buf(),
                2,
                1.0,
                Some(4),
            )],
        }])
        .unwrap()
    };

    // A. Opening another file dismisses the offer and removes last-session.json.
    LastSession::save(&profile, Some(&one_doc(&doc_a))).unwrap();
    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep_b = readers.inert_pdf_pages(doc_b.clone(), vec![PAGE; 4]);
    cx.update(|cx| window::open(options.clone(), vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    sync_history(cx);
    assert!(cx.read(has_last_session));

    cx.update(|cx| {
        let opened = Opened::open(doc_b.clone(), None, readers.clone(), None).unwrap();
        present(opened, false, cx);
    });
    cx.run_until_parked();
    sync_history(cx);
    assert!(!cx.read(has_last_session));
    assert!(!profile.join(LAST_SESSION_FILE).exists());

    // B. Clear History clears both recent entries / reading positions and last-session.json.
    cx.update(|cx| {
        opened_file(&doc_b, cx);
        save_last_session(Some(one_doc(&doc_a)), cx);
    });
    sync_history(cx);
    assert!(cx.read(has_last_session));
    assert!(!cx.read(|cx| recent_entries(cx).is_empty()));
    assert!(profile.join(LAST_SESSION_FILE).exists());

    cx.update(clear_recent);
    sync_history(cx);
    assert!(!cx.read(has_last_session));
    assert!(cx.read(|cx| recent_entries(cx).is_empty()));
    assert!(!profile.join(LAST_SESSION_FILE).exists());

    // C. Quitting with only a blank Start tab leaves no last-session.json.
    cx.update(|cx| {
        for handle in workspaces(cx) {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        save_last_session(Some(one_doc(&doc_a)), cx);
        window::open(options.clone(), vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    sync_history(cx);
    assert!(profile.join(LAST_SESSION_FILE).exists());
    clean_quit(cx);
    assert!(!profile.join(LAST_SESSION_FILE).exists());

    // D. Diagnostic / no-profile mode persists nothing on disk.
    let options_private = cx.update(|cx| setup_profile(None, cx));
    cx.update(|cx| {
        save_last_session(Some(one_doc(&doc_a)), cx);
        window::open(options_private, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    assert!(!cx.read(has_last_session));
}

#[gpui::test]
fn privacy_remove_single_file_setting_off_quit_anyway_split_whiteboard_and_clear_history_errors(
    cx: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let doc_a = write_pdf(&docs, "private-a.pdf");
    let doc_b = write_pdf(&docs, "private-b.pdf");

    let two_docs = LastSession::from_windows(vec![LastWindow {
        layout: LayoutNode::leaf("pane-1"),
        panes: vec![LastPane {
            pane_id: "pane-1".into(),
            tab_ids: vec!["t1".into(), "t2".into()],
            active_tab_id: Some("t1".into()),
        }],
        active_pane_id: Some("pane-1".into()),
        tabs: vec![
            last_tab_for("t1", "pane-1", doc_a.clone(), 2, 1.0, Some(6)),
            last_tab_for("t2", "pane-1", doc_b.clone(), 3, 1.0, Some(6)),
        ],
    }])
    .unwrap();
    LastSession::save(&profile, Some(&two_docs)).unwrap();

    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep_a = readers.inert_pdf_pages(doc_a.clone(), vec![PAGE; 6]);
    cx.update(|cx| {
        opened_file(&doc_a, cx);
        opened_file(&doc_b, cx);
        window::open(options.clone(), vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    sync_history(cx);

    // 1. Removing one file from Recent prunes its path from last_session and last-session.json.
    cx.update(|cx| remove_recent(doc_a.clone(), cx));
    sync_history(cx);
    assert_eq!(
        cx.read(last_session)
            .expect("doc_b remains")
            .document_paths(),
        vec![doc_b.clone()]
    );
    assert_eq!(
        LastSession::load(Some(&profile))
            .expect("doc_b remains on disk")
            .document_paths(),
        vec![doc_b.clone()]
    );
    cx.update(|cx| remove_recent(doc_b.clone(), cx));
    sync_history(cx);
    assert!(!cx.read(has_last_session));
    assert!(!profile.join(LAST_SESSION_FILE).exists());

    // 2. Turning rememberDocumentView off erases last-session.json immediately and stops quit writes.
    cx.update(|cx| save_last_session(Some(two_docs.clone()), cx));
    sync_history(cx);
    assert!(profile.join(LAST_SESSION_FILE).exists());
    cx.update(|cx| Settings::set_preference(PreferenceEdit::RememberDocumentView(false), cx));
    sync_history(cx);
    assert!(!cx.read(has_last_session));
    assert!(!profile.join(LAST_SESSION_FILE).exists());

    // Clean quit while rememberDocumentView is off must NOT write last-session.json.
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let _ = handle.update(cx, |workspace, window, cx| {
        let opened = Opened::open(doc_a.clone(), None, readers.clone(), None).unwrap();
        workspace.open_document(opened, false, false, None, window, cx);
    });
    cx.run_until_parked();
    clean_quit(cx);
    assert!(
        !profile.join(LAST_SESSION_FILE).exists(),
        "clean quit with rememberDocumentView off must not write last-session.json"
    );

    // 3. Re-enable setting; Quit Anyway (finish_quit(false)) must clear any older last-session.json.
    cx.update(|cx| {
        Settings::set_preference(PreferenceEdit::RememberDocumentView(true), cx);
        save_last_session(Some(two_docs.clone()), cx);
    });
    sync_history(cx);
    assert!(profile.join(LAST_SESSION_FILE).exists());
    cx.update(|cx| {
        cx.global_mut::<Session>().quitting = Some(Quitting {
            attempt: 1,
            answers: Confirmations::default(),
            allow_unpreserved: true,
            preserving: false,
            work_written: false,
            windowless: false,
            ended: false,
        });
        finish_quit(false, cx);
    });
    sync_history(cx);
    assert!(
        !profile.join(LAST_SESSION_FILE).exists(),
        "Quit Anyway must clear stale last-session.json"
    );

    // Use a new session: a process committed to Quit Anyway refuses new windows.
    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep = readers.inert_pdf_pages(doc_a.clone(), vec![PAGE; 6]);
    cx.update(|cx| {
        let opened = Opened::open(doc_a.clone(), None, readers.clone(), None).unwrap();
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| save_last_session(Some(two_docs.clone()), cx));
    cx.run_until_parked();
    sync_history(cx);
    assert!(cx.read(has_last_session));
    let wb_handle = cx.read(|cx| workspaces(cx)[0]);
    let _ = wb_handle.update(cx, |workspace, window, cx| {
        workspace.run(Action::NewWhiteboard, window, cx);
    });
    cx.run_until_parked();
    sync_history(cx);
    assert!(
        !cx.read(has_last_session),
        "split-pane New Whiteboard must dismiss last-session offer"
    );
    assert!(!profile.join(LAST_SESSION_FILE).exists());

    // 5. Clear History settles a cut replacement journal/backup of last-session.json.
    let last_path = profile.join(LAST_SESSION_FILE);
    let old_bytes = serde_json::to_vec_pretty(&two_docs).unwrap();
    let (backup, journal) =
        crate::store::replace::write_cut_01637_replace(&last_path, &old_bytes, b"{}");
    assert!(!last_path.exists() && backup.exists() && journal.exists());
    cx.update(clear_recent);
    sync_history(cx);
    assert!(!last_path.exists());
    assert!(!backup.exists());
    assert!(!journal.exists());
    assert_eq!(LastSession::load(Some(&profile)), None);

    // 6. When a corrupt/unsettleable journal prevents clearing last-session.json, Clear History
    //    must surface an error notice to the reader instead of pretending it succeeded.
    let (bad_backup, bad_journal) =
        crate::store::replace::write_cut_01637_replace(&last_path, &old_bytes, b"{}");
    std::fs::remove_file(&bad_backup).unwrap();
    assert!(bad_journal.exists());
    cx.update(clear_recent);
    sync_history(cx);
    let err_nodes = draw_a11y(wb_handle, cx);
    let expected_clear_err = cx.read(|cx| {
        cx.global::<Settings>()
            .active
            .strings
            .text("errors.recent.clear")
            .to_owned()
    });
    assert!(
        a11y_has_label(&err_nodes, &expected_clear_err),
        "Clear History must tell the reader when last-session.json cannot be cleared; expected {expected_clear_err:?} in {err_nodes}"
    );
}

#[gpui::test]
fn recent_files_shows_reading_progress_in_wide_and_compact_and_hides_when_setting_off(
    cx: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();

    let novel = write_pdf(&docs, "novel.pdf");
    let cover = write_pdf(&docs, "cover.pdf");
    let leaflet = write_pdf(&docs, "leaflet.pdf");
    let unread = write_pdf(&docs, "unread.pdf");

    let witness_of = |path: &Path| {
        crate::application::grant::Grant::acquire(path.to_path_buf())
            .unwrap()
            .fact()
    };
    let view = |page: usize, total: usize| ReadingView {
        current_page: page,
        page_count: total,
        zoom: 1.0,
        zoom_mode: "fit-width".into(),
        view_mode: "single".into(),
        continuous_scroll: true,
        view_rotation: 0,
        anchor: None,
    };
    let mut recent = Recent::load(Some(&profile), false).unwrap();
    for path in [&unread, &leaflet, &cover, &novel] {
        recent.opened(path).unwrap();
    }
    assert!(
        recent
            .remember(&novel, &witness_of(&novel), view(42, 180))
            .unwrap()
    );
    assert!(
        recent
            .remember(&cover, &witness_of(&cover), view(1, 10))
            .unwrap()
    );
    assert!(
        recent
            .remember(&leaflet, &witness_of(&leaflet), view(1, 1))
            .unwrap()
    );

    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    cx.update(|cx| window::open(options, vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);

    // Wide layout: shows "Page 42 of 180" on its own muted second line for novel.pdf only
    // after background verification confirms novel.pdf is unchanged on disk.
    {
        let mut visual = VisualTestContext::from_window(handle.window(), cx);
        visual.simulate_accessibility_activation();
        visual.run_until_parked();
        let wide_nodes = visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            serde_json::to_value(crate::ui::a11y_nodes(window)).unwrap()
        });
        assert!(
            visual.debug_bounds("recent-progress-0").is_some(),
            "expected muted second-line progress element in wide layout"
        );
        assert!(
            visual.debug_bounds("recent-progress-1").is_none(),
            "page 1 row must not render a progress line"
        );
        assert!(
            a11y_has_label(&wide_nodes, "novel.pdf  ·  Page 42 of 180"),
            "expected progress in wide Recent Files row: {wide_nodes}"
        );
        assert!(
            !a11y_has_label(&wide_nodes, "Page 1 of 10"),
            "page 1 must be omitted"
        );
        assert!(
            !a11y_has_label(&wide_nodes, "Page 1 of 1"),
            "single-page document must be omitted"
        );
    }

    // Compact layout: narrow window moves progress onto the time line cleanly.
    {
        let mut visual = VisualTestContext::from_window(handle.window(), cx);
        visual.simulate_resize(size(px(480.), px(640.)));
        visual.simulate_accessibility_activation();
        visual.run_until_parked();
        let compact_nodes = visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            serde_json::to_value(crate::ui::a11y_nodes(window)).unwrap()
        });
        assert!(
            visual.debug_bounds("recent-progress-0").is_none(),
            "compact layout puts progress on the time line rather than a third line"
        );
        assert!(
            visual.debug_bounds("recent-meta-0").is_some(),
            "expected compact meta line"
        );
        assert!(
            a11y_has_label(&compact_nodes, "Page 42 of 180"),
            "expected progress in compact Recent Files row: {compact_nodes}"
        );
    }

    // Turning rememberDocumentView off immediately omits reading progress.
    cx.update(|cx| Settings::set_preference(PreferenceEdit::RememberDocumentView(false), cx));
    cx.run_until_parked();
    let off_nodes = draw_a11y(handle, cx);
    assert!(
        !a11y_has_label(&off_nodes, "Page 42 of 180"),
        "progress must be omitted when rememberDocumentView is off: {off_nodes}"
    );
}

#[gpui::test]
fn recent_files_hides_unverified_or_stale_progress_when_file_replaced_on_disk(
    cx: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let novel = write_pdf(&docs, "novel.pdf");

    let witness = crate::application::grant::Grant::acquire(novel.clone())
        .unwrap()
        .fact();
    let mut recent = Recent::load(Some(&profile), false).unwrap();
    recent.opened(&novel).unwrap();
    assert!(
        recent
            .remember(
                &novel,
                &witness,
                ReadingView {
                    current_page: 42,
                    page_count: 180,
                    zoom: 1.0,
                    zoom_mode: "fit-width".into(),
                    view_mode: "single".into(),
                    continuous_scroll: true,
                    view_rotation: 0,
                    anchor: None,
                },
            )
            .unwrap()
    );

    // Replace novel.pdf on disk with different bytes before the next launch.
    std::fs::write(&novel, b"%PDF-1.4\n%different-book-shorter\n%%EOF\n").unwrap();

    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    cx.update(|cx| window::open(options, vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    sync_history(cx);

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let nodes = draw_a11y(handle, cx);
    assert!(
        !a11y_has_label(&nodes, "Page 42 of 180"),
        "replaced file must never display stale Page 42 of 180 in Recent Files: {nodes}"
    );
}

#[gpui::test]
fn startup_with_file_arg_skips_loading_last_session(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let doc_a = write_pdf(&docs, "a.pdf");
    let doc_b = write_pdf(&docs, "b.pdf");

    let saved = LastSession::from_windows(vec![LastWindow {
        layout: LayoutNode::leaf("pane-1"),
        panes: vec![LastPane {
            pane_id: "pane-1".into(),
            tab_ids: vec!["t1".into()],
            active_tab_id: Some("t1".into()),
        }],
        active_pane_id: Some("pane-1".into()),
        tabs: vec![last_tab_for("t1", "pane-1", doc_a, 3, 1.0, Some(6))],
    }])
    .unwrap();
    LastSession::save(&profile, Some(&saved)).unwrap();

    // Launching with an explicit file argument skips loading last-session.json altogether.
    cx.update(|cx| setup_profile_with_options(Some(profile.clone()), Some(doc_b), cx));
    cx.run_until_parked();
    sync_history(cx);
    assert!(
        !cx.read(has_last_session),
        "launch with file argument must skip loading last-session.json"
    );
}

#[gpui::test]
fn crash_checkpoint_takes_precedence_over_the_clean_quit_offer(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let recovered = write_pdf(root.path(), "recovered.pdf");
    let previous = write_pdf(root.path(), "previous.pdf");
    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    cx.update(|cx| {
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf(recovered.clone(), PAGE);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    cx.update(write_checkpoints);
    assert!(futures::executor::block_on(cx.read(checkpoints_written)).unwrap());
    sync_history(cx);
    let saved = LastSession::from_windows(vec![LastWindow {
        layout: LayoutNode::leaf("pane"),
        panes: vec![LastPane {
            pane_id: "pane".into(),
            tab_ids: vec!["tab".into()],
            active_tab_id: Some("tab".into()),
        }],
        active_pane_id: Some("pane".into()),
        tabs: vec![last_tab_for("tab", "pane", previous, 1, 1.0, Some(1))],
    }])
    .unwrap();
    LastSession::save(&profile, Some(&saved)).unwrap();

    let mut restarted = cx.new_app();
    let options = restarted.update(|cx| setup_profile(Some(profile.clone()), cx));
    let _reader = restarted.read(|cx| cx.global::<Session>().readers.inert_pdf(recovered, PAGE));
    restarted
        .spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    restarted.run_until_parked();
    sync_history(&mut restarted);
    restarted.read(|cx| {
        let windows = workspaces(cx);
        assert_eq!(windows.len(), 1);
        let tabs = windows[0].read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].3.read(cx).title(cx), "recovered.pdf");
        assert!(!has_last_session(cx));
    });
    assert!(!profile.join(LAST_SESSION_FILE).exists());
}
