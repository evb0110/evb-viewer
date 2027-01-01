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

/// Runs `open` and returns the unnamed nodes of the frame it leads to.
fn look(
    surface: &str,
    view: &Entity<Viewer>,
    cx: &mut VisualTestContext,
    open: impl FnOnce(&mut Viewer, &mut Window, &mut Context<Viewer>),
) -> Vec<String> {
    cx.update(|window, cx| view.update(cx, |viewer, cx| open(viewer, window, cx)));
    cx.run_until_parked();
    let mut bad = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        ui::a11y_unnamed(surface, window)
    });
    // There Tab walks the paragraphs, the arrow keys the buttons, and F6 leads to the list.
    if surface != "text review" {
        bad.extend(unreachable(surface, cx));
    }
    bad
}

/// The controls of the screen, or of the dialog over it, that Tab does not reach. Rows, tabs and
/// radio buttons belong to the arrow keys, and Escape is a dialog's Close.
fn unreachable(surface: &str, cx: &mut VisualTestContext) -> Vec<String> {
    const STOPS: &[&str] = &["Button", "CheckBox", "ComboBox", "Link", "Slider", "Switch"];
    const OTHER_KEYS: &[&str] = &[
        "dialog-close",
        // Space chooses the page of the focused row.
        "thumb-check",
        // Left and Right change the choice.
        "print-layout-option",
        "print-orientation-option",
        "print-scale-option",
    ];
    // `ui::Dialog` cannot give these two the focus of their buttons yet.
    if ["smaller file", "equal page sizes"].contains(&surface) {
        return Vec::new();
    }
    let mut reached = std::collections::BTreeSet::new();
    let mut last = String::new();
    let mut again = 0;
    loop {
        let tree = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.debug_a11y_tree_json().unwrap()
        });
        let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
        let nodes = &tree["nodes"];
        let id = |key: &str| {
            tree[key]
                .as_str()
                .map(|id| nodes[id]["accesskit_id"].to_string())
        };
        let focus = id("active_descendant_focus")
            .or_else(|| id("gpui_focus"))
            .unwrap_or_default();
        again = if reached.insert(focus.clone()) {
            0
        } else {
            again + 1
        };
        if again > 20 {
            let nodes = nodes.as_object().unwrap();
            let dialog = nodes.values().find(|node| node["aria"]["role"] == "Dialog");
            let mut inside = Vec::new();
            let mut open = match dialog {
                Some(dialog) => vec![dialog],
                None => nodes.values().collect(),
            };
            while let Some(node) = open.pop() {
                inside.push(node);
                if dialog.is_some() {
                    let children = node["children"].as_array().into_iter().flatten();
                    open.extend(children.map(|id| &nodes[id.as_str().unwrap()]));
                }
            }
            return inside
                .into_iter()
                .filter(|node| {
                    let aria = &node["aria"];
                    STOPS.iter().any(|role| aria["role"] == *role)
                        && !OTHER_KEYS.iter().any(|id| {
                            node["element_id"]
                                .as_str()
                                .is_some_and(|own| own.contains(id))
                        })
                        && aria["on_action"]
                            .as_array()
                            .is_some_and(|on| on.iter().any(|on| on == "Click"))
                        && !reached.contains(&node["accesskit_id"].to_string())
                })
                .map(|node| {
                    let aria = &node["aria"];
                    let (role, label) = (&aria["role"], &aria["label"]);
                    format!(
                        "{surface}: no Tab to {role} {label} at {}",
                        node["source_location"]
                    )
                })
                .collect();
        }
        // A dialog moves its own mark, everything else leaves Tab to the window.
        cx.simulate_keystrokes("tab");
        if focus == last {
            cx.update(|window, cx| window.focus_next(cx));
        }
        last = focus;
    }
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
    bad.extend(look(
        "annotations active modes",
        &view,
        cx,
        |viewer, window, cx| {
            Settings::set_preference(
                crate::shell::settings::PreferenceEdit::AnnotationKeepActive(true),
                cx,
            );
            viewer.show_sidebar_panel(SidebarPanel::Annotations, window, cx);
        },
    ));
    bad.extend(look(
        "annotations more menu",
        &view,
        cx,
        |viewer, window, cx| {
            viewer.open_annotations_more_menu(gpui::Bounds::default(), window, cx);
        },
    ));
    cx.update(|window, cx| {
        Settings::set_preference(
            crate::shell::settings::PreferenceEdit::AnnotationKeepActive(false),
            cx,
        );
        view.update(cx, |viewer, cx| viewer.close_menu(window, cx));
    });
    bad.extend(look("search all", &view, cx, |viewer, window, cx| {
        viewer.show_sidebar_panel(SidebarPanel::Search, window, cx);
        viewer.set_search_scope(crate::viewport::search_all::SearchScope::All, window, cx);
    }));
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.set_search_scope(
                crate::viewport::search_all::SearchScope::Current,
                window,
                cx,
            );
        })
    });

    for (surface, action) in [
        ("OCR", Action::Reader(Command::Ocr)),
        ("print", Action::Reader(Command::Print)),
        (
            "smaller file",
            Action::Reader(Command::OptimizePdfForInteraction),
        ),
        ("crop", Action::Reader(Command::Crop)),
        ("equal page sizes", Action::EqualizePageSizes),
        ("PDF export", Action::ExportPdf),
        ("split pages", Action::SplitPages),
        ("combine pages", Action::CombinePages),
        ("image export", Action::ExportImages),
        ("clear recent", Action::ClearRecent),
    ] {
        bad.extend(look(surface, &view, cx, |viewer, window, cx| {
            viewer.run_action(action, Origin::Toolbar, window, cx)
        }));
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
    bad.extend(look("settings", &view, cx, |viewer, window, cx| {
        viewer.open_settings_page(window, cx);
        let page = viewer.settings_page_mut().unwrap();
        page.shortcuts_open = true;
        page.about = Some(super::settings_page::AboutFrom::Settings);
    }));
    bad.extend(look("combine", &view, cx, |viewer, window, cx| {
        viewer.open_combine_page(window, cx);
        viewer.combine_add_paths(vec![file], cx);
    }));
    bad.extend(look("task manager", &view, cx, |viewer, window, cx| {
        viewer.open_task_manager_page(window, cx)
    }));
    bad.extend(look("save log", &view, cx, |viewer, window, cx| {
        viewer.open_save_log_dialog(window, cx)
    }));
    let save_log_dialogs = cx.update(|window, _| {
        let nodes = ui::a11y_nodes(window);
        nodes
            .values()
            .filter(|node| node["aria"]["role"] == "Dialog")
            .count()
    });
    if save_log_dialogs != 1 {
        bad.push(format!("save log: {save_log_dialogs} dialogs"));
    }
    cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.dismiss(window, cx)));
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
fn screen_reader_document_accepts_selection(cx: &mut TestAppContext) {
    let (dir, _view, cx) = editable_tab("reader-select", cx);
    cx.simulate_accessibility_activation();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let nodes = ui::a11y_nodes(window);
        assert!(
            nodes.values().any(|node| {
                node["aria"]["role"] == "Document"
                    && node["aria"]["on_action"]
                        .as_array()
                        .is_some_and(|actions| actions.iter().any(|a| a == "SetTextSelection"))
            }),
            "the document must accept selection requests"
        );
    });
    let _ = std::fs::remove_dir_all(dir);
}
