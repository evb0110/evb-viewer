//! Behavioral tests for reading memory (issue #3611): normal-quit last-session
//! offer on Start, missing-file reporting, Clear History and no-profile
//! isolation, and Recent Files reading progress lines.
use super::*;
use crate::{
    layout::PageBox,
    shell::settings::{PreferenceEdit, Settings},
    viewport::Zoom,
    workspace::{
        last_session::{FILE as LAST_SESSION_FILE, LastPane, LastSession, LastTab, LastWindow},
        layout::Node as LayoutNode,
        recent::ReadingView,
    },
};
use gpui::{TestAppContext, VisualTestContext, px, size};
use std::collections::HashSet;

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

fn setup_profile(profile: Option<PathBuf>, cx: &mut App) -> Options {
    crate::field::install(cx);
    cx.set_global(Settings::load(profile.as_deref()));
    crate::ui::install(cx);
    crate::application::install_test_workspace(cx);
    crate::assistant::runtime::install_with(None, true, vec![], cx);
    let options = Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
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

fn sync_history(cx: &mut TestAppContext) {
    let rx = cx.read(sync_history_for_test);
    cx.run_until_parked();
    let _ = futures::executor::block_on(rx);
    cx.run_until_parked();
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

    // 2. Normal quit writes last-session.json and keeps crash checkpoints empty.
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
    assert!((saved_alpha.zoom - 1.25).abs() < 0.01);
    let saved_beta = saved_session.windows[0]
        .tabs
        .iter()
        .find(|tab| tab.file_name == "beta.pdf")
        .expect("saved beta.pdf");
    assert_eq!(saved_beta.current_page, 6);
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
    //    and clears the Start row & file.
    let _ = start_handle.update(cx, |workspace, window, cx| {
        workspace.reopen_last_session(window, cx);
    });
    cx.run_until_parked();
    sync_history(cx);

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
            LastTab {
                tab_id: "t1".into(),
                pane_id: "pane-1".into(),
                path: present.clone(),
                file_name: "kept.pdf".into(),
                current_page: 4,
                zoom: 1.1,
                zoom_mode: "custom".into(),
                continuous_scroll: true,
                view_mode: "single".into(),
                view_rotation: 0,
                anchor: None,
            },
            LastTab {
                tab_id: "t2".into(),
                pane_id: "pane-1".into(),
                path: gone_one.clone(),
                file_name: "missing-one.pdf".into(),
                current_page: 2,
                zoom: 1.0,
                zoom_mode: "fit-width".into(),
                continuous_scroll: true,
                view_mode: "single".into(),
                view_rotation: 0,
                anchor: None,
            },
        ],
    }])
    .unwrap();
    LastSession::save(&profile, Some(&saved)).unwrap();

    let options = cx.update(|cx| setup_profile(Some(profile.clone()), cx));
    let readers = cx.read(|cx| cx.global::<Session>().readers.clone());
    let _keep = readers.inert_pdf_pages(present.clone(), vec![PAGE; 6]);
    cx.update(|cx| window::open(options.clone(), vec![Seed::blank()], None, cx));
    cx.run_until_parked();

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let _ = handle.update(cx, |workspace, window, cx| {
        workspace.reopen_last_session(window, cx);
    });
    cx.run_until_parked();
    sync_history(cx);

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
            LastTab {
                tab_id: "t1".into(),
                pane_id: "pane-1".into(),
                path: gone_one,
                file_name: "missing-one.pdf".into(),
                current_page: 2,
                zoom: 1.0,
                zoom_mode: "fit-width".into(),
                continuous_scroll: true,
                view_mode: "single".into(),
                view_rotation: 0,
                anchor: None,
            },
            LastTab {
                tab_id: "t2".into(),
                pane_id: "pane-1".into(),
                path: gone_two,
                file_name: "missing-two.pdf".into(),
                current_page: 3,
                zoom: 1.0,
                zoom_mode: "fit-width".into(),
                continuous_scroll: true,
                view_mode: "single".into(),
                view_rotation: 0,
                anchor: None,
            },
        ],
    }])
    .unwrap();
    cx.update(|cx| save_last_session(Some(two_missing), cx));
    sync_history(cx);
    let _ = handle.update(cx, |workspace, window, cx| {
        workspace.reopen_last_session(window, cx);
    });
    cx.run_until_parked();
    sync_history(cx);
    let notices = cx.read(|cx| handle.read(cx).unwrap().notice_texts_for_test());
    assert!(
        notices
            .iter()
            .any(|text| text.contains("missing-one.pdf, missing-two.pdf")),
        "expected tabs.reopenMissingFiles notice, got: {notices:?}"
    );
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
            tabs: vec![LastTab {
                tab_id: "t1".into(),
                pane_id: "pane-1".into(),
                path: path.to_path_buf(),
                file_name: path.file_name().unwrap().to_string_lossy().into_owned(),
                current_page: 2,
                zoom: 1.0,
                zoom_mode: "fit-width".into(),
                continuous_scroll: true,
                view_mode: "single".into(),
                view_rotation: 0,
                anchor: None,
            }],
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

    // Wide layout: shows "Page 42 of 180" on its own muted second line for novel.pdf only.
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
