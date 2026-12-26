//! System notifications for long jobs that finish while another program is in front.
//!
//! One owner tracks every delivered job notification tag and its destination window/tab so that:
//! - notifications only post when EVB Viewer has no active window (`cx.active_window().is_none()`);
//! - activating a notification brings EVB Viewer and the owning window/tab to the front and
//!   dismisses the notification;
//! - returning to the owning window dismisses any delivered notifications for that window;
//! - diagnostic and automated sessions never send OS notifications.
use super::{session, window::WorkspaceHandle};
use gpui::{
    AnyWindowHandle, App, Global, SharedString, SystemNotification, SystemNotificationResponse,
};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(Clone)]
pub enum Target {
    /// Any tab displaying the document `key` (or `fallback` if `key` has not opened in a tab yet).
    Document { key: u64, fallback: Option<u64> },
    /// A specific viewer tab (used by exports, optimization and combine errors).
    Tab { id: String, document: Option<u64> },
}

impl Target {
    pub fn document(key: u64) -> Self {
        Self::Document {
            key,
            fallback: None,
        }
    }

    pub fn document_with_fallback(key: u64, fallback: u64) -> Self {
        Self::Document {
            key,
            fallback: Some(fallback),
        }
    }
}

#[derive(Default)]
struct JobNotices {
    enabled: bool,
    /// Tags whose OS banner is currently active and should be dismissed on window focus.
    active_banners: HashSet<SharedString>,
    /// Tag -> target routing kept across window activation so an async notification response
    /// still activates the owning tab even if the OS activated the window first.
    routes: HashMap<SharedString, Target>,
}

impl Global for JobNotices {}

/// Installs the background long-job notification owner for this session.
/// Pass `enabled = false` for diagnostic or scripted runs.
pub fn install(enabled: bool, cx: &mut App) {
    cx.set_global(JobNotices {
        enabled,
        active_banners: HashSet::new(),
        routes: HashMap::new(),
    });
    if enabled {
        cx.on_system_notification_response(handle_response);
    }
}

/// Posts a system notification if EVB Viewer is interactive and another program is in front.
pub fn notify(
    tag: impl Into<SharedString>,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    target: Target,
    cx: &mut App,
) {
    if !cx
        .try_global::<JobNotices>()
        .is_some_and(|notices| notices.enabled)
    {
        return;
    }
    if cx.active_window().is_some() {
        return;
    }
    let tag: SharedString = tag.into();
    let title: SharedString = title.into();
    let body: SharedString = body.into();
    let notices = cx.global_mut::<JobNotices>();
    notices.active_banners.insert(tag.clone());
    notices.routes.insert(tag.clone(), target);
    cx.show_system_notification(SystemNotification {
        tag,
        title,
        body,
        actions: Vec::new(),
    });
}

/// Dismisses any delivered job notifications whose target lives in `window` (or is no longer open).
pub fn window_activated(window: AnyWindowHandle, cx: &mut App) {
    let Some((active_banners, routes)) = cx.try_global::<JobNotices>().map(|notices| {
        (
            notices.active_banners.clone(),
            notices
                .routes
                .iter()
                .map(|(tag, target)| (tag.clone(), target.clone()))
                .collect::<Vec<_>>(),
        )
    }) else {
        return;
    };
    if active_banners.is_empty() && routes.is_empty() {
        return;
    }
    let window_id = window.window_id();
    let mut to_dismiss = Vec::new();
    let mut closed_routes = Vec::new();
    for (tag, target) in routes {
        match resolve_target(&target, cx) {
            Some((handle, _)) => {
                if handle.window_id() == window_id && active_banners.contains(&tag) {
                    to_dismiss.push(tag);
                }
            }
            None => {
                if active_banners.contains(&tag) {
                    to_dismiss.push(tag.clone());
                }
                closed_routes.push(tag);
            }
        }
    }
    if to_dismiss.is_empty() && closed_routes.is_empty() {
        return;
    }
    let notices = cx.global_mut::<JobNotices>();
    for tag in &to_dismiss {
        notices.active_banners.remove(tag);
    }
    for tag in &closed_routes {
        notices.routes.remove(tag);
    }
    for tag in to_dismiss {
        cx.dismiss_system_notification(&tag).detach();
    }
}

/// Formats a notification body from an optional file name (never a full path) and detail line.
pub fn document_body(name: Option<&str>, detail: Option<&str>) -> String {
    let name = name.map(str::trim).filter(|name| !name.is_empty());
    let detail = detail.map(str::trim).filter(|detail| !detail.is_empty());
    match (name, detail) {
        (Some(name), Some(detail)) if detail.contains(name) => detail.to_owned(),
        (Some(name), Some(detail)) => format!("{name} · {detail}"),
        (Some(name), None) => name.to_owned(),
        (None, Some(detail)) => detail.to_owned(),
        (None, None) => String::new(),
    }
}

/// Extracts only the basename of `path`, avoiding private directory paths in OS notifications.
pub fn file_name(path: &Path) -> Option<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

fn handle_response(response: SystemNotificationResponse, cx: &mut App) {
    let target = cx
        .has_global::<JobNotices>()
        .then(|| {
            let notices = cx.global_mut::<JobNotices>();
            notices.active_banners.remove(&response.tag);
            notices.routes.remove(&response.tag)
        })
        .flatten();
    cx.dismiss_system_notification(&response.tag).detach();
    let resolved = target
        .as_ref()
        .and_then(|target| resolve_target(target, cx))
        .map(|(handle, tab)| (handle, Some(tab)))
        .or_else(|| session::front(cx).map(|handle| (handle, None)));
    let Some((handle, tab)) = resolved else {
        return;
    };
    cx.activate(true);
    let _ = handle.update(cx, |workspace, window, cx| {
        session::activate_if_inactive(window);
        if let Some(tab) = tab {
            workspace.activate_tab(&tab, window, cx);
        }
    });
}

fn resolve_target(target: &Target, cx: &App) -> Option<(WorkspaceHandle, String)> {
    let mut windows = session::workspaces(cx);
    if let Some(front) = session::front(cx)
        && let Some(index) = windows
            .iter()
            .position(|handle| handle.window_id() == front.window_id())
    {
        let front = windows.remove(index);
        windows.insert(0, front);
    }
    match target {
        Target::Document { key, fallback } => find_document_tab(&windows, *key, cx)
            .or_else(|| (*fallback).and_then(|key| find_document_tab(&windows, key, cx))),
        Target::Tab { id, document } => {
            for handle in &windows {
                if let Ok(workspace) = handle.read(cx)
                    && workspace.agent_tabs().1.iter().any(|(tab, ..)| *tab == id)
                {
                    return Some((*handle, id.clone()));
                }
            }
            document.and_then(|key| find_document_tab(&windows, key, cx))
        }
    }
}

fn find_document_tab(
    windows: &[WorkspaceHandle],
    key: u64,
    cx: &App,
) -> Option<(WorkspaceHandle, String)> {
    for handle in windows {
        let Ok(workspace) = handle.read(cx) else {
            continue;
        };
        let (active_tab, tabs) = workspace.agent_tabs();
        // Prefer the active tab if this document is shown in multiple tabs of the same window.
        if let Some(active) = active_tab
            && tabs.iter().any(|(tab, _, _, viewer)| {
                *tab == active
                    && viewer
                        .read(cx)
                        .shared()
                        .is_some_and(|doc| doc.read(cx).key == key)
            })
        {
            return Some((*handle, active.clone()));
        }
        if let Some((tab, ..)) = tabs.into_iter().find(|(_, _, _, viewer)| {
            viewer
                .read(cx)
                .shared()
                .is_some_and(|doc| doc.read(cx).key == key)
        }) {
            return Some((*handle, tab.clone()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ocr::{
            chooser::Pages,
            run::{Finish, Outline},
        },
        pilot_edit::Adopted,
        shell::settings::Settings,
        viewport::{Options, TabSeed},
        workspace::{
            document::SharedDocument,
            recent::Recent,
            window::{self, Seed},
        },
    };
    use gpui::AppContext;
    use std::path::PathBuf;

    fn test_options(pilot: bool) -> Options {
        Options {
            pilot,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: std::time::Duration::ZERO,
            edits: None,
            memory: None,
        }
    }

    fn setup_workspace(
        name: &str,
        cx: &mut gpui::TestAppContext,
    ) -> (
        PathBuf,
        WorkspaceHandle,
        gpui::Entity<SharedDocument>,
        String,
        String,
    ) {
        let dir = crate::store::testing::scratch(name);
        let pdf_a = dir.join("book-a.pdf");
        let pdf_b = dir.join("book-b.pdf");
        std::fs::write(&pdf_a, b"%PDF-1.4\n").unwrap();
        std::fs::write(&pdf_b, b"%PDF-1.4\n").unwrap();
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };

        cx.update(|cx| {
            cx.set_app_identity("com.evb.viewer.test", "EVB Viewer");
            let options = session::tests::test_session(cx);
            let opened_a = cx
                .global::<session::Session>()
                .readers
                .inert_pdf(pdf_a.clone(), page);
            let opened_b = cx
                .global::<session::Session>()
                .readers
                .inert_pdf(pdf_b.clone(), page);
            window::open(
                options,
                vec![
                    Seed::of(TabSeed {
                        tab_id: Some("tab-a".into()),
                        initial: Some(Ok(opened_a)),
                        ..TabSeed::default()
                    }),
                    Seed::of(TabSeed {
                        tab_id: Some("tab-b".into()),
                        initial: Some(Ok(opened_b)),
                        ..TabSeed::default()
                    }),
                ],
                None,
                cx,
            );
        });
        cx.run_until_parked();
        let (handle, doc_a) = cx.read(|cx| {
            let handle = session::workspaces(cx)[0];
            let workspace = handle.read(cx).unwrap();
            let (_, tabs) = workspace.agent_tabs();
            let doc_a = tabs
                .into_iter()
                .find(|(tab, ..)| *tab == "tab-a")
                .and_then(|(_, _, _, viewer)| viewer.read(cx).shared().cloned())
                .expect("tab-a should attach its shared document");
            (handle, doc_a)
        });
        (dir, handle, doc_a, "tab-a".into(), "tab-b".into())
    }

    #[gpui::test]
    fn exports_of_one_document_keep_distinct_alerts(cx: &mut gpui::TestAppContext) {
        let (dir, handle, doc, tab, _) = setup_workspace("export-alerts", cx);
        handle
            .update(cx, |workspace, window, cx| {
                workspace.activate_tab(&tab, window, cx);
                workspace.choose_split_for_test(
                    crate::workspace::layout::Direction::Right,
                    window,
                    cx,
                );
            })
            .unwrap();
        cx.run_until_parked();
        gpui::VisualTestContext::from_window(handle.window(), cx).deactivate_window();
        cx.run_until_parked();
        cx.update(|cx| {
            let key = doc.read(cx).key;
            let views: Vec<_> = handle
                .read(cx)
                .unwrap()
                .agent_tabs()
                .1
                .into_iter()
                .filter(|(_, _, _, viewer)| viewer.read(cx).shared() == Some(&doc))
                .map(|(_, _, _, viewer)| viewer.clone())
                .collect();
            assert_eq!(views.len(), 2);
            for (view, line) in views.into_iter().zip(["Images saved", "DOCX saved"]) {
                view.update(cx, |viewer, cx| {
                    viewer.set_export_outcome_for_test(line, cx);
                    viewer.notify_export(key, String::new(), cx);
                });
            }
        });
        let shown = cx.shown_system_notifications();
        assert_eq!(shown.len(), 2);
        assert_ne!(shown[0].tag, shown[1].tag);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn export_click_follows_tab_to_new_window(cx: &mut gpui::TestAppContext) {
        let (dir, source, doc, tab, _) = setup_workspace("moved-export", cx);
        gpui::VisualTestContext::from_window(source.window(), cx).deactivate_window();
        cx.run_until_parked();
        source
            .update(cx, |workspace, window, cx| {
                let key = doc.read(cx).key;
                let viewer = workspace
                    .agent_tabs()
                    .1
                    .into_iter()
                    .find(|(id, ..)| **id == tab)
                    .unwrap()
                    .3;
                viewer.update(cx, |viewer, cx| {
                    viewer.set_export_outcome_for_test("Images saved", cx);
                    viewer.notify_export(key, String::new(), cx);
                });
                workspace.transfer(&tab, window::Target::NewWindow, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let tag = cx.shown_system_notifications()[0].tag.clone();
        let destination = cx.read(|cx| {
            session::workspaces(cx)
                .into_iter()
                .find(|handle| handle.window_id() != source.window_id())
                .unwrap()
        });
        source
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(session::front(cx).unwrap().window_id(), source.window_id()));
        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag,
            action_id: None,
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                cx.active_window().unwrap().window_id(),
                destination.window_id()
            );
            assert_eq!(destination.read(cx).unwrap().agent_tabs().0, Some(&tab));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ocr_notifies_system_only_when_no_window_is_active_and_activates_tab_on_click(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, handle, doc_a, tab_a, tab_b) = setup_workspace("job-notice-ocr", cx);
        let key_a = cx.read(|cx| doc_a.read(cx).key);
        let tag = SharedString::from(format!("job-ocr-{key_a}"));

        // Start focused on tab-b while OCR finishes on tab-a.
        cx.update(|cx| {
            handle
                .update(cx, |workspace, window, cx| {
                    window.activate_window();
                    assert!(workspace.activate_tab(&tab_b, window, cx));
                })
                .unwrap();
        });
        cx.run_until_parked();

        // While EVB Viewer is in front, finishing OCR must NOT send an OS notification.
        cx.update(|cx| {
            assert!(cx.active_window().is_some());
            doc_a.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 3 });
                doc.ocr_committed(
                    &run,
                    Adopted { after: 2 },
                    Outline {
                        read: 3,
                        ..Outline::default()
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert!(
            cx.shown_system_notifications().is_empty(),
            "foreground app must not post OS notifications"
        );

        // Switch away to another program (no active EVB Viewer window).
        gpui::VisualTestContext::from_window(handle.window(), cx).deactivate_window();
        cx.run_until_parked();
        cx.read(|cx| assert!(cx.active_window().is_none()));

        // A cancelled run must never notify.
        cx.update(|cx| {
            doc_a.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 3 });
                doc.end_ocr(&run, Finish::Cancelled, 1, cx);
            });
        });
        cx.run_until_parked();
        assert!(cx.shown_system_notifications().is_empty());

        // A completed run while another app is in front posts one system notification.
        cx.update(|cx| {
            doc_a.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 3 });
                doc.ocr_committed(
                    &run,
                    Adopted { after: 3 },
                    Outline {
                        read: 2,
                        textless: 1,
                        ..Outline::default()
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();

        let shown = cx.shown_system_notifications();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].tag, tag);
        assert_eq!(
            shown[0].title.as_ref(),
            "OCR complete - PDF is now searchable"
        );
        assert_eq!(
            shown[0].body.as_ref(),
            "book-a.pdf · 2 pages got text. 1 page got none. Not saved yet."
        );
        assert!(
            !shown[0].body.contains(dir.to_string_lossy().as_ref()),
            "notification body must never leak full filesystem paths"
        );

        // Clicking the OS notification brings the owning window and tab to the front and dismisses it.
        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag: tag.clone(),
            action_id: None,
        });
        cx.run_until_parked();

        assert_eq!(cx.dismissed_system_notifications(), vec![tag]);
        cx.read(|cx| {
            assert_eq!(
                cx.active_window().map(|w| w.window_id()),
                Some(handle.window_id())
            );
            let (active, _) = handle.read(cx).unwrap().agent_tabs();
            assert_eq!(active.map(String::as_str), Some(tab_a.as_str()));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn activating_the_owning_window_dismisses_stale_job_notifications(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, handle, doc_a, _, _) = setup_workspace("job-notice-dismiss-on-focus", cx);
        let key_a = cx.read(|cx| doc_a.read(cx).key);
        let tag = SharedString::from(format!("job-ocr-{key_a}"));

        gpui::VisualTestContext::from_window(handle.window(), cx).deactivate_window();
        cx.run_until_parked();

        cx.update(|cx| {
            doc_a.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 2 });
                doc.ocr_committed(
                    &run,
                    Adopted { after: 2 },
                    Outline {
                        read: 2,
                        ..Outline::default()
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert_eq!(cx.delivered_system_notifications().len(), 1);

        // Switching back to the window clears its stale system notification.
        cx.update(|cx| {
            handle
                .update(cx, |_, window, _| window.activate_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(cx.dismissed_system_notifications(), vec![tag]);
        assert!(cx.delivered_system_notifications().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn clicking_a_notification_after_window_activation_still_activates_the_target_tab(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, handle, doc_a, tab_a, tab_b) = setup_workspace("job-notice-focus-race", cx);
        let key_a = cx.read(|cx| doc_a.read(cx).key);
        let tag = SharedString::from(format!("job-ocr-{key_a}"));

        // Focus tab-b, then switch to another app while OCR finishes on tab-a.
        cx.update(|cx| {
            handle
                .update(cx, |workspace, window, cx| {
                    window.activate_window();
                    assert!(workspace.activate_tab(&tab_b, window, cx));
                })
                .unwrap();
        });
        cx.run_until_parked();
        gpui::VisualTestContext::from_window(handle.window(), cx).deactivate_window();
        cx.run_until_parked();

        cx.update(|cx| {
            doc_a.update(cx, |doc, cx| {
                let run = doc.admit_ocr_for_test(Pages::All { count: 2 });
                doc.ocr_committed(
                    &run,
                    Adopted { after: 2 },
                    Outline {
                        read: 2,
                        ..Outline::default()
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert_eq!(cx.shown_system_notifications().len(), 1);

        // Simulate OS activating the window BEFORE delivering the async notification response.
        cx.update(|cx| {
            handle
                .update(cx, |_, window, _| window.activate_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(cx.dismissed_system_notifications(), vec![tag.clone()]);
        cx.read(|cx| {
            let (active, _) = handle.read(cx).unwrap().agent_tabs();
            assert_eq!(active.map(String::as_str), Some(tab_b.as_str()));
        });

        // The async click callback arrives afterwards and must still route to tab-a.
        cx.simulate_system_notification_response(SystemNotificationResponse {
            tag,
            action_id: None,
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let (active, _) = handle.read(cx).unwrap().agent_tabs();
            assert_eq!(active.map(String::as_str), Some(tab_a.as_str()));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn closed_document_does_not_post_system_notification(cx: &mut gpui::TestAppContext) {
        let (dir, handle, _, _, _) = setup_workspace("job-notice-closed-doc", cx);
        gpui::VisualTestContext::from_window(handle.window(), cx).deactivate_window();
        cx.run_until_parked();

        // A document with zero open views (closed tab) must not post OS notifications.
        let closed_pdf = dir.join("closed.pdf");
        std::fs::write(&closed_pdf, b"%PDF-1.4\n").unwrap();
        let closed_doc =
            cx.update(|cx| cx.new(|cx| SharedDocument::new(closed_pdf, "rev".into(), None, cx)));
        cx.update(|cx| {
            closed_doc.update(cx, |doc, cx| {
                assert_eq!(doc.views(), 0);
                let run = doc.admit_ocr_for_test(Pages::All { count: 2 });
                doc.ocr_committed(
                    &run,
                    Adopted { after: 2 },
                    Outline {
                        read: 2,
                        ..Outline::default()
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert!(
            cx.shown_system_notifications().is_empty(),
            "closed document must not post a dead OS notification"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn diagnostic_sessions_never_post_system_notifications(cx: &mut gpui::TestAppContext) {
        assert!(!test_options(false).is_diagnostic());
        assert!(test_options(true).is_diagnostic());
        let mut with_log = test_options(false);
        with_log.log = Some(PathBuf::from("/tmp/log.jsonl"));
        assert!(with_log.is_diagnostic());
        let mut with_cycles = test_options(false);
        with_cycles.cycles = Some(1);
        assert!(with_cycles.is_diagnostic());
        let mut with_script = test_options(false);
        with_script.script = vec![crate::viewport::Step::Open];
        assert!(with_script.is_diagnostic());
        let mut with_edits = test_options(false);
        with_edits.edits = Some(PathBuf::from("/tmp/edits.json"));
        assert!(with_edits.is_diagnostic());

        cx.update(|cx| {
            cx.set_app_identity("com.evb.viewer.test", "EVB Viewer");
            cx.set_global(Settings::load(None));
            session::install(
                None,
                None,
                Recent::load(None, false).unwrap(),
                with_log,
                (800., 600.),
                cx,
            );
            notify(
                "job-ocr-1",
                "OCR complete",
                "book.pdf",
                Target::document(1),
                cx,
            );
        });
        cx.run_until_parked();
        assert!(cx.shown_system_notifications().is_empty());
    }
}
