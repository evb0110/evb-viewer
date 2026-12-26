//! Every screen, menu and dialog as a screen reader sees it: nothing without a name.
use super::*;
use crate::viewport::{
    review::tests::{ready_review_page, sample_page},
    tab::{
        Panel as SidebarPanel,
        tests::{editable_tab, uneditable_tab},
    },
};
use gpui::{TestAppContext, VisualTestContext};

/// Runs `open` and returns the unnamed nodes or valueless combo boxes of the frame it leads to.
fn look(
    surface: &str,
    view: &Entity<Viewer>,
    cx: &mut VisualTestContext,
    open: impl FnOnce(&mut Viewer, &mut Window, &mut Context<Viewer>),
) -> Vec<String> {
    cx.update(|window, cx| view.update(cx, |viewer, cx| open(viewer, window, cx)));
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        check_frame(surface, window)
    })
}

fn check_frame(surface: &str, window: &Window) -> Vec<String> {
    let mut bad = ui::a11y_unnamed(surface, window);
    for (id, node) in ui::a11y_nodes(window) {
        if node["aria"]["role"] == "ComboBox"
            && node["aria"]["value"]
                .as_str()
                .is_none_or(|value| value.trim().is_empty())
        {
            bad.push(format!(
                "{surface}: ComboBox {id} has no aria value ({node})"
            ));
        }
    }
    bad
}

#[gpui::test]
fn every_document_screen_names_its_controls(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (dir, view, cx) = editable_tab("a11y-document", cx);
    cx.simulate_accessibility_activation();
    cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    let mut bad = look("reader", &view, cx, |viewer, window, cx| {
        window.activate_window();
        viewer.toggle_sidebar(window, cx);
    });
    let supports_text_selection = cx.update(|window, _| {
        ui::a11y_nodes(window).values().any(|node| {
            node["aria"]["role"] == "Document"
                && node["aria"]["on_action"]
                    .as_array()
                    .is_some_and(|actions| actions.iter().any(|a| a == "SetTextSelection"))
        })
    });
    if !supports_text_selection {
        bad.push("reader: Document node must advertise SetTextSelection".into());
    }
    for (surface, panel) in [
        ("pages", SidebarPanel::Pages),
        ("annotations", SidebarPanel::Annotations),
        ("bookmarks", SidebarPanel::Bookmarks),
        ("search", SidebarPanel::Search),
    ] {
        bad.extend(look(surface, &view, cx, |viewer, window, cx| {
            viewer.show_sidebar_panel(panel, window, cx)
        }));
    }

    for (surface, action) in [
        ("OCR", Action::Reader(Command::Ocr)),
        ("print", Action::Reader(Command::Print)),
        (
            "smaller file",
            Action::Reader(Command::OptimizePdfForInteraction),
        ),
        ("crop", Action::Reader(Command::Crop)),
        ("equal page sizes", Action::EqualizePageSizes),
        ("image export", Action::ExportImages),
        ("clear recent", Action::ClearRecent),
    ] {
        bad.extend(look(surface, &view, cx, |viewer, window, cx| {
            viewer.run_action(action, Origin::Toolbar, window, cx)
        }));
        let dialogs = cx.update(|window, _| {
            let nodes = ui::a11y_nodes(window);
            assert!(
                !nodes.values().any(|node| node["aria"]["role"] == "Document"
                    && node["aria"]["on_action"]
                        .as_array()
                        .is_some_and(|actions| actions.iter().any(|a| a == "SetTextSelection"))),
                "{surface} exposed a background selection action"
            );
            let is_dialog = |node: &&serde_json::Value| node["aria"]["role"] == "Dialog";
            nodes.values().filter(is_dialog).count()
        });
        if dialogs != 1 {
            bad.push(format!("{surface}: {dialogs} dialogs"));
        }
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.dismiss(window, cx)));
    }

    for (surface, open_dialog) in [
        (
            "password",
            Box::new(
                |viewer: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>| {
                    let locked = dir.join("locked.pdf");
                    viewer.show_password_for_test(locked, false, window, cx);
                },
            ) as Box<dyn FnOnce(&mut Viewer, &mut Window, &mut Context<Viewer>)>,
        ),
        (
            "confirm close",
            Box::new(
                |viewer: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>| {
                    viewer.show_panel(
                        Panel::ConfirmClose {
                            target: viewer.next_document,
                            scope: crate::workspace::close::Scope::Tab,
                            changes: Default::default(),
                        },
                        window,
                        cx,
                    );
                },
            ),
        ),
    ] {
        bad.extend(look(surface, &view, cx, open_dialog));
        let dialogs = cx.update(|window, _| {
            let nodes = ui::a11y_nodes(window);
            let is_dialog = |node: &&serde_json::Value| node["aria"]["role"] == "Dialog";
            nodes.values().filter(is_dialog).count()
        });
        if dialogs != 1 {
            bad.push(format!("{surface}: {dialogs} dialogs"));
        }
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.dismiss(window, cx)));
    }

    bad.extend(look("page numbering", &view, cx, |viewer, window, cx| {
        viewer.run_action(Action::NumberPages, Origin::Toolbar, window, cx)
    }));
    for (surface, actions, trigger, label) in [
        (
            "annotate menu",
            ANNOTATE_MENU,
            "toolbar-annotate",
            "mobile.annotate",
        ),
        (
            "scan menu",
            SCAN_OCR_MENU,
            "toolbar-scan-ocr",
            "toolbar.scanAndOcr",
        ),
    ] {
        bad.extend(look(surface, &view, cx, |viewer, window, cx| {
            viewer.open_command_menu(actions, trigger, label, window, cx)
        }));
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.close_menu(window, cx)));
    }
    for (surface, origin) in [("app menu", Origin::Platform), ("tools", Origin::Toolbar)] {
        bad.extend(look(surface, &view, cx, |viewer, window, cx| {
            viewer.run_action(Action::Menu, origin, window, cx)
        }));
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.close_menu(window, cx)));
    }
    cx.simulate_resize(gpui::size(gpui::px(420.), gpui::px(800.)));
    bad.extend(look("compact tools", &view, cx, |viewer, window, cx| {
        viewer.run_action(Action::Menu, Origin::Toolbar, window, cx)
    }));
    cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.dismiss(window, cx)));

    cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    bad.extend(look("text review", &view, cx, |viewer, window, cx| {
        ready_review_page(viewer, sample_page("Read me", None), window, cx)
    }));
    assert!(bad.is_empty(), "{bad:#?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn every_screen_without_a_document_names_its_controls(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (dir, view, cx) = editable_tab("a11y-empty", cx);
    let file = dir.join("one.pdf");
    std::fs::write(&file, b"%PDF-1.4\n").unwrap();
    cx.simulate_accessibility_activation();
    let mut bad = look("start", &view, cx, |viewer, _, cx| {
        viewer.document = None;
        viewer.status = Status::Empty;
        cx.notify();
    });
    let start_has_text_selection = cx.update(|window, _| {
        ui::a11y_nodes(window).values().any(|node| {
            node["aria"]["role"] == "Document"
                && node["aria"]["on_action"]
                    .as_array()
                    .is_some_and(|actions| actions.iter().any(|a| a == "SetTextSelection"))
        })
    });
    if start_has_text_selection {
        bad.push("start: must not advertise SetTextSelection without a document".into());
    }
    bad.extend(look("settings", &view, cx, |viewer, window, cx| {
        viewer.open_settings_page(window, cx);
        let page = viewer.controls.settings_page.as_mut().unwrap();
        page.shortcuts_open = true;
    }));
    let settings_combos = cx.update(|window, _| {
        ui::a11y_nodes(window)
            .values()
            .filter(|node| node["aria"]["role"] == "ComboBox")
            .count()
    });
    if settings_combos < 3 {
        bad.push(format!(
            "settings: expected at least 3 ComboBox controls, found {settings_combos}"
        ));
    }
    bad.extend(look("about", &view, cx, |viewer, _, cx| {
        viewer.controls.settings_page.as_mut().unwrap().about =
            Some(super::settings_page::AboutFrom::Settings);
        cx.notify();
    }));
    bad.extend(look("combine", &view, cx, |viewer, window, cx| {
        viewer.open_combine_page(window, cx);
        viewer.combine_add_paths(vec![file], cx);
    }));
    bad.extend(look("task manager", &view, cx, |viewer, window, cx| {
        viewer.open_task_manager_page(window, cx)
    }));
    assert!(bad.is_empty(), "{bad:#?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn scan_cleanup_names_its_controls_and_tab_reaches_its_commands(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    // No edit state, so detection starts no engine.
    let (dir, view, cx) = uneditable_tab("a11y-scan", cx);
    cx.simulate_accessibility_activation();
    cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    let bad = look("scan cleanup", &view, cx, |viewer, window, cx| {
        viewer.toggle_scan(window, cx)
    });
    assert!(bad.is_empty(), "{bad:#?}");

    let mut reached = std::collections::BTreeSet::new();
    for _ in 0..200 {
        cx.update(|window, cx| {
            window.focus_next(cx);
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            if let Some(focus) = tree["gpui_focus"].as_str()
                && let Some(label) = tree["nodes"][focus]["aria"]["label"].as_str()
            {
                reached.insert(label.to_owned());
            }
        });
    }
    let labels = cx.read(|cx| {
        let strings = &cx.global::<Settings>().active.strings;
        let pages = view.read(cx).pages().len();
        [
            strings.text("common.back").to_owned(),
            strings.count("scanCleanup.cleanUpAll", pages),
        ]
    });
    for label in labels {
        assert!(reached.contains(&label), "Tab reaches only {reached:?}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn assistant_panel_and_guide_name_every_control(cx: &mut TestAppContext) {
    use crate::{
        assistant::runtime,
        pilot_edit::PilotEdit,
        shell::settings::PreferenceEdit,
        viewport::Options,
        workspace::{
            document::SharedDocument,
            recent::Recent,
            session::{self, Session},
            window::{self, Seed},
        },
    };
    use std::time::Duration;

    cx.executor().allow_parking();
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("sample.pdf");
    std::fs::write(&path, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let options = Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: Duration::ZERO,
        edits: None,
        memory: None,
    };
    cx.update(|cx| {
        crate::field::install(cx);
        cx.set_global(Settings::load(None));
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        crate::ui::install(cx);
        crate::application::install_test_workspace(cx);
        let recent = Recent::load(None, false).unwrap();
        session::install(None, None, recent, options.clone(), (1200., 800.), cx);
        crate::shell::install(cx);
        runtime::install_with(Some(profile.path().to_path_buf()), true, Vec::new(), cx);
        let opened = cx.global::<Session>().readers.inert_pdf(
            path.clone(),
            crate::layout::PageBox {
                view_box: [0., 0., 612., 792.],
                rotation: 0,
                user_unit: 1.,
            },
        );
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx)));
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| session::workspaces(cx)[0]);
    let mut visual = VisualTestContext::from_window(handle.window(), cx);
    visual.simulate_accessibility_activation();
    visual.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));

    handle
        .update(&mut visual, |workspace, window, cx| {
            let tab = workspace.agent_tabs().0.cloned();
            let viewer = workspace.active_viewer().cloned();
            crate::assistant::panel::toggle(tab, viewer, window, cx);
        })
        .unwrap();
    visual.refresh().unwrap();
    visual.run_until_parked();
    let mut bad = visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let mut issues = check_frame("assistant panel", window);
        let has_panel = ui::a11y_nodes(window)
            .values()
            .any(|n| n["aria"]["role"] == "Complementary");
        if !has_panel {
            issues.push("assistant panel: Complementary region did not render".into());
        }
        issues
    });

    visual.update(|window, cx| {
        crate::assistant::panel::open_guide(window, cx);
    });
    visual.refresh().unwrap();
    visual.run_until_parked();
    bad.extend(visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let mut issues = check_frame("assistant mcp guide", window);
        let nodes = ui::a11y_nodes(window);
        if !nodes.values().any(|node| {
            let aria = &node["aria"];
            node["element_id"] == r#"Name("mcp-guide-status")"#
                && aria["role"] == "Status"
                && aria["label"].as_str().is_some_and(|text| !text.is_empty())
                && aria["label"] == aria["value"]
        }) {
            issues.push("assistant mcp guide: missing spoken setup status".into());
        }
        let dialogs = nodes
            .values()
            .filter(|n| n["aria"]["role"] == "Dialog")
            .count();
        if dialogs != 1 {
            issues.push(format!("assistant mcp guide: {dialogs} dialogs"));
        }
        issues
    }));
    assert!(bad.is_empty(), "{bad:#?}");
}
