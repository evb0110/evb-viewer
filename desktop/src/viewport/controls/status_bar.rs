//! Stable-parity reader status bar (`PdfStatusBar.vue`, `usePageStatusBar.ts`,
//! `AppUpdateStatusItem.vue`): file reveal & path on the left; file size, zoom,
//! save state (saving -> failed -> dirty -> clean) with failed-save retry, and
//! app version / update pill on the right (C5, W44).
use super::{Action, Command, Origin, Settings, Status, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::ui::{ControlStates as _, Held};
use crate::workspace::document::{SaveFailure, SaveKind};
use crate::{
    application::update,
    shell::{
        catalog::Strings,
        commands::Focus,
        reveal,
        theme::{KeyboardControl, Theme},
    },
    ui::{TooltipExt as _, tokens},
};
use evb_ui::Look;
use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, Role, SharedString, Window, div, prelude::*, px,
};
use std::time::Duration;

/// Stable's status-bar tooltip delay (`PdfStatusBar.vue`: `:delay-duration="800"`).
const STATUSBAR_TOOLTIP_DELAY: Duration = Duration::from_millis(800);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveDotState {
    Idle,
    Saving,
    Failed,
    Dirty,
    /// Work is pending, but there are no PDF edits to write yet.
    Unsaved,
    Earlier,
    Clean,
}

fn resolve_save_dot_state(
    focus: Focus,
    visual_pending: bool,
    unsaved: bool,
    earlier: bool,
) -> SaveDotState {
    if !focus.pdf || visual_pending {
        SaveDotState::Idle
    } else if focus.saving {
        SaveDotState::Saving
    } else if focus.save_failed {
        SaveDotState::Failed
    } else if focus.dirty {
        SaveDotState::Dirty
    } else if focus.recognizing || unsaved {
        SaveDotState::Unsaved
    } else if earlier {
        SaveDotState::Earlier
    } else {
        SaveDotState::Clean
    }
}

pub(in crate::viewport) fn revision_file_bytes(revision: &str) -> Option<u64> {
    revision.split('-').next()?.parse::<u64>().ok()
}

pub(super) fn save_dot_tint(state: SaveDotState, theme: Theme) -> gpui::Hsla {
    match state {
        SaveDotState::Idle | SaveDotState::Saving | SaveDotState::Clean => theme.muted,
        SaveDotState::Earlier => theme.warning,
        SaveDotState::Failed => theme.error,
        SaveDotState::Dirty | SaveDotState::Unsaved => theme.primary,
    }
}

/// Resolves the folder button's accessible name and tooltip matching Stable's
/// `usePageStatusBar.ts::statusShowInFolderLabel`: `"Reveal in Folder"` when an
/// on-disk file can be revealed, and `"No file open"` when disabled.
pub(crate) fn status_folder_label(can_show_in_folder: bool, strings: &Strings) -> String {
    if can_show_in_folder {
        strings.text("status.showInFolder").to_owned()
    } else {
        strings.text("status.noFileOpen").to_owned()
    }
}

pub(in crate::viewport) fn status_save_action(failure: Option<SaveKind>) -> Action {
    match failure {
        // A copy that failed needs a new name too, and never the document's own.
        Some(SaveKind::SaveAs | SaveKind::NewCopy) => Action::Reader(Command::SaveAs),
        Some(SaveKind::Repair) => Action::RepairAndSave,
        Some(SaveKind::Save) | None => Action::Reader(Command::Save),
    }
}

/// Resolves the save indicator's `(icon, visible_label, aria_label, tooltip)`
/// matching Stable's `usePageStatusBar.ts` and `PdfStatusBar.vue`.
pub(crate) fn status_save_copy(
    state: SaveDotState,
    failure: Option<SaveKind>,
    strings: &Strings,
) -> (&'static str, String, String, String) {
    let same = |icon, text: String| (icon, text.clone(), text.clone(), text);
    let text = |key| strings.text(key).to_owned();
    match state {
        SaveDotState::Saving => same("ph:circle-notch", text("status.savingChanges")),
        SaveDotState::Failed if failure.is_none() => {
            same("ph:warning-circle", text("status.saveFailed"))
        }
        SaveDotState::Failed => {
            // Lead with the action so a narrow status bar never hides the destination choice.
            let action = strings.text(match failure {
                // This one asks for a folder.
                Some(SaveKind::NewCopy) => "localPdf.saveCopy",
                _ => status_save_action(failure).descriptor().1,
            });
            same(
                "ph:warning-circle",
                format!("{action} · {}", strings.text("status.saveFailed")),
            )
        }
        SaveDotState::Unsaved => same("ph:floppy-disk", text("tabs.unsavedChanges")),
        SaveDotState::Dirty => (
            "ph:floppy-disk",
            text("status.saveChanges"),
            text("status.saveChanges"),
            text("status.unsavedChanges"),
        ),
        SaveDotState::Earlier => same("ph:warning-circle", text("status.earlierVersion")),
        SaveDotState::Clean => (
            "ph:check",
            text("status.saved"),
            text("status.allSaved"),
            text("status.allSaved"),
        ),
        SaveDotState::Idle => (
            "ph:floppy-disk",
            String::new(),
            text("toolbar.save"),
            String::new(),
        ),
    }
}

/// Resolves the status bar's left-side file label matching Stable's
/// `PdfStatusBar.vue`: shows the full file path when a document is open,
/// or `No file open` on the Settings tab and empty views.
pub(crate) fn status_file_label(
    file_path: Option<&std::path::Path>,
    is_settings_page: bool,
    title: &str,
    strings: &Strings,
) -> String {
    if is_settings_page {
        return strings.text("status.noFileOpen").to_owned();
    }
    if let Some(full) = file_path
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
    {
        return full;
    }
    if title.is_empty() {
        strings.text("status.noFileOpen").to_owned()
    } else {
        title.to_owned()
    }
}

fn divider(theme: Theme, scale: f32) -> gpui::Div {
    div()
        .flex_none()
        .w(px(tokens::STATUSBAR_DIVIDER_WIDTH))
        .h(px(12. * scale))
        .bg(theme.border)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::viewport) struct SaveStatus {
    target: (gpui::EntityId, Option<u64>, Option<SaveFailure>),
    failure: Option<SaveKind>,
    dot: SaveDotState,
    action: Action,
    enabled: bool,
    working: bool,
}

impl Viewer {
    pub(in crate::viewport) fn status_save(
        &self,
        pane: gpui::EntityId,
        focus: Focus,
        visual_pending: bool,
        cx: &gpui::App,
    ) -> SaveStatus {
        let target @ (_, document, failed) = self.status_save_target(pane, cx);
        let failure = failed
            .filter(|failed| document.is_some_and(|id| failed.owner == Some((pane, id))))
            .map(|failed| failed.kind);
        let action = status_save_action(failure);
        let state = action.state(focus);
        let earlier = self
            .shared()
            .is_some_and(|doc| doc.read(cx).earlier_version);
        SaveStatus {
            target,
            failure,
            action,
            dot: resolve_save_dot_state(focus, visual_pending, self.shows_unsaved(cx), earlier),
            enabled: state.enabled,
            working: state.working,
        }
    }

    fn status_save_target(
        &self,
        pane: gpui::EntityId,
        cx: &gpui::App,
    ) -> (gpui::EntityId, Option<u64>, Option<SaveFailure>) {
        (
            pane,
            self.document.as_ref().map(|doc| doc.id),
            self.shared().and_then(|shared| shared.read(cx).failed_save),
        )
    }

    pub(super) fn document_file_bytes(&self) -> Option<u64> {
        // While it draws, the window asks no drive.
        revision_file_bytes(&self.document.as_ref()?.revision)
    }

    /// Renders Stable's 1.9 rem status bar at the bottom of the reader pane.
    pub(in crate::viewport) fn status_bar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, SaveStatus) {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = Look::of(cx).scale(window);
        let strings = active.strings.clone();
        let width = crate::ui::content_size(window).width;
        // PdfStatusBar.vue hides file and zoom metrics in the compact row.
        let compact = width <= px(640.);
        let show_save_label = width > px(800.);

        let is_start_tool = self.is_tool_page() || self.keeping_start_while_opening(cx);
        let has_document = !is_start_tool && self.document.is_some();
        let visual_pending = matches!(self.status, Status::Opening | Status::Presenting);

        let file_path = (!is_start_tool).then(|| self.file(cx)).flatten();
        let can_show_in_folder = file_path.as_deref().is_some_and(|p| p.is_absolute());
        let title = self.title(cx);
        let display_name = status_file_label(file_path.as_deref(), is_start_tool, &title, &strings);
        let full_path = file_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty());

        let show_in_folder_label = status_folder_label(can_show_in_folder, &strings);
        let folder_icon_size = 13.5 * scale;
        let mut folder_btn = div()
            .id("status-show-in-folder")
            .debug_selector(|| "status-show-in-folder".into())
            .role(Role::Button)
            .aria_label(SharedString::from(show_in_folder_label.clone()))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(tokens::STATUSBAR_ACTION_SIZE * scale))
            .rounded(px(tokens::RADIUS_SM))
            .text_color(if can_show_in_folder {
                theme.muted
            } else {
                theme.muted.opacity(tokens::OPACITY_DISABLED)
            })
            .child(crate::ui::motion::icon(
                "ph:folder-open",
                px(folder_icon_size),
                if can_show_in_folder {
                    theme.muted
                } else {
                    theme.muted.opacity(tokens::OPACITY_DISABLED)
                },
            ));
        if let Some(path) = file_path.clone().filter(|p| p.is_absolute()) {
            folder_btn = folder_btn
                .keyboard_control(theme)
                .control_states(theme.bar.lifting(theme.text), false)
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_: &ClickEvent, _, cx| {
                    let _ = reveal::reveal_in_folder(&path, cx);
                });
        } else {
            folder_btn =
                folder_btn.a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
        }
        let folder_tip = show_in_folder_label;
        let folder_btn = folder_btn.app_tooltip_with(folder_tip, "", "", STATUSBAR_TOOLTIP_DELAY);

        let path_tip = full_path.unwrap_or_else(|| display_name.clone());
        let path_label = div()
            .id("status-file-path")
            .debug_selector(|| "status-file-path".into())
            .flex_initial()
            .min_w_0()
            .max_w(px(512. * scale))
            .truncate()
            .text_ellipsis_middle()
            .child(format!("\u{2068}{display_name}\u{2069}"))
            .app_tooltip_with(path_tip, "", "", STATUSBAR_TOOLTIP_DELAY);

        let left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(tokens::STATUSBAR_FILE_GAP * scale))
            .child(folder_btn)
            .child(path_label);

        let mut metrics = div().flex_none().flex().items_center().gap(px(10. * scale));

        let mut has_metric = false;
        if has_document && !visual_pending && !compact {
            let size_text = match self.document_file_bytes() {
                Some(bytes) => strings
                    .text("status.fileSizeValue")
                    .replace("{size}", &strings.format_bytes(bytes)),
                None => strings.text("status.fileSizeUnknown").to_owned(),
            };
            metrics = metrics.child(
                div()
                    .id("status-file-size")
                    .debug_selector(|| "status-file-size".into())
                    .whitespace_nowrap()
                    .child(size_text),
            );
            has_metric = true;
        }
        if has_metric && !self.scan_open() {
            let zoom_text = strings
                .text("status.zoomValue")
                .replace("{zoom}", &self.shown_zoom_percent().to_string());
            metrics = metrics.child(divider(theme, scale)).child(
                div()
                    .id("status-zoom")
                    .debug_selector(|| "status-zoom".into())
                    .min_w(px(74. * scale))
                    .whitespace_nowrap()
                    .child(zoom_text),
            );
        }

        if has_metric {
            metrics = metrics.child(divider(theme, scale));
        }
        let focus = self.visual_focus_state(window, cx);
        let save = self.status_save(cx.entity_id(), focus, visual_pending, cx);
        let target @ (_, document, failed) = save.target;
        let tint = save_dot_tint(save.dot, theme);
        let (icon_name, label, aria_label, tooltip) =
            status_save_copy(save.dot, save.failure, &strings);
        let mut save_btn = div()
            .id("status-save-state")
            .debug_selector(|| "status-save-state".into())
            .role(Role::Button)
            .aria_label(SharedString::from(aria_label))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4. * scale))
            .h(px(tokens::STATUSBAR_ACTION_SIZE * scale))
            .px(px(6. * scale))
            .rounded(px(tokens::RADIUS_SM))
            .text_color(tint)
            .child(crate::ui::motion::icon(icon_name, px(13.5 * scale), tint))
            .when(show_save_label && !label.is_empty(), |button| {
                button.child(
                    div()
                        .max_w(px(192. * scale))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .truncate()
                        .child(label)
                        // The widest text holds the place, so a save moves nothing beside it.
                        .children(
                            ["status.saveChanges", "status.savingChanges", "status.saved"]
                                .map(|key| strings.text(key).to_owned())
                                .map(|text| div().invisible().h_0().child(text)),
                        ),
                )
            });
        if save.dot != SaveDotState::Idle && (save.enabled || save.working) {
            // GPUI can redraw the bar between mouse down and mouse up. Keep the
            // pressed target across that redraw, including a switch of active pane.
            let press =
                window.use_keyed_state("status-save-press", cx, |_, _| std::cell::Cell::new(None));
            let down = press.clone();
            save_btn = save_btn
                .keyboard_control(theme)
                .control_states(theme.bar, if save.working { Held::Open } else { Held::Off })
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    down.read(cx).set(Some(target));
                    window.prevent_default();
                })
                .on_click(cx.listener(move |viewer, event: &ClickEvent, window, cx| {
                    let pressed = press.read(cx).take();
                    if (matches!(event, ClickEvent::Mouse(_)) && pressed != Some(target))
                        || (failed.is_some() && save.failure.is_none())
                        || viewer.status_save_target(cx.entity_id(), cx) != target
                    {
                        viewer.editor.feedback_key("status.saveFailed");
                        cx.notify();
                        return;
                    }
                    viewer.dispatch(save.action, Origin::StatusBar, document, window, cx);
                }));
        } else {
            // "Saved" tells a state. Anything else names a command that waits.
            let waits = !matches!(
                save.dot,
                SaveDotState::Clean | SaveDotState::Earlier | SaveDotState::Saving
            );
            save_btn = crate::ui::press::refuse(
                save_btn.when(waits, |button| button.opacity(tokens::OPACITY_DISABLED)),
            );
        }
        metrics = metrics.child(save_btn.when(!tooltip.is_empty(), |button| {
            button.app_tooltip_with(tooltip, "", "", STATUSBAR_TOOLTIP_DELAY)
        }));
        has_metric = true;

        // Update status slot (`AppUpdateStatusItem.vue`): projected purely from
        // ongoing update state inside a fixed reserved width so document metrics
        // never shift when checks or downloads start.
        if let Some(status) = update::status_presentation(cx) {
            if has_metric {
                metrics = metrics.child(divider(theme, scale));
            }
            let tint = match status.tone {
                update::StatusTone::Muted => theme.muted,
                update::StatusTone::Primary => theme.primary,
                update::StatusTone::Warning => theme.warning,
            };
            let is_idle = status.idle;
            let focus = self.controls.update_status_focus.clone();
            let tooltip = status.tooltip.clone();
            let label_el = div().min_w_0().truncate().child(status.label.clone());
            let icon_el = crate::ui::motion::icon(status.icon, px(12.5 * scale), tint);

            let mut control = div()
                .id("status-update")
                .debug_selector(|| "status-update".into())
                .track_focus(&focus)
                .flex()
                .items_center()
                .gap(px(4. * scale))
                .max_w_full()
                .h(px(tokens::STATUSBAR_ACTION_SIZE * scale))
                .px(px(6. * scale))
                .rounded(px(tokens::RADIUS_SM))
                .text_color(tint);

            control = control
                .child(label_el)
                .children(status.percent_label)
                .child(icon_el);
            if is_idle {
                control = control.aria_description(
                    strings
                        .text("about.version")
                        .replace("{version}", evb_updater::APP_VERSION),
                );
            }
            if let Some(action) = status.action {
                let shown = update::offer_frame(cx);

                control = control
                    .role(Role::Button)
                    .aria_label(SharedString::from(status.tooltip))
                    .keyboard_control(theme)
                    .control_states(
                        theme.bar.lifting(if is_idle { theme.text } else { tint }),
                        false,
                    )
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| match action {
                        update::StatusAction::Settings => {
                            crate::workspace::session::show_updates(cx)
                        }
                        update::StatusAction::Run(command) => {
                            update::perform_shown(command, &shown, cx)
                        }
                    }));
            } else {
                control = control.message(Voice::Status, status.label).tab_stop(false);
            }

            let slot = div()
                .id("status-update-slot")
                .flex_none()
                .w(px(216. * scale))
                .flex()
                .items_center()
                .justify_end()
                .child(control.app_tooltip_with(tooltip, "", "", STATUSBAR_TOOLTIP_DELAY));
            metrics = metrics.child(slot);
        }

        let bar = div()
            .id("status-bar")
            .debug_selector(|| "status-bar".to_owned())
            .role(Role::Group)
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(tokens::STATUSBAR_GAP * scale))
            .h(px((tokens::STATUSBAR_HEIGHT * scale).round()))
            .px(px(12. * scale))
            .bg(theme.chrome)
            .border_t_1()
            .border_color(theme.border)
            .text_color(theme.muted)
            .text_size(px(tokens::STATUSBAR_FONT_SIZE * scale))
            .when(!compact, |bar| bar.child(left))
            .when(compact, |bar| bar.justify_end())
            .child(metrics);
        (bar.into_any_element(), save)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot_edit::PilotEdit;

    #[test]
    fn save_dot_precedence_matches_stable_saving_failed_dirty_clean() {
        let mut focus = Focus {
            saving: true,
            save_failed: true,
            dirty: true,
            ..Focus::default()
        };
        let dot = |focus| resolve_save_dot_state(focus, false, false, false);
        assert_eq!(dot(focus), SaveDotState::Idle);
        focus.pdf = true;
        assert_eq!(
            resolve_save_dot_state(focus, true, true, false),
            SaveDotState::Idle
        );
        assert_eq!(dot(focus), SaveDotState::Saving);
        focus.saving = false;
        assert_eq!(dot(focus), SaveDotState::Failed);
        focus.dirty = false;
        assert_eq!(dot(focus), SaveDotState::Failed);
        focus.save_failed = false;
        assert_eq!(dot(focus), SaveDotState::Clean);
        focus.recognizing = true;
        assert_eq!(dot(focus), SaveDotState::Unsaved);
        focus.dirty = true;
        assert_eq!(dot(focus), SaveDotState::Dirty);
    }

    impl Viewer {
        pub(crate) fn assert_save_label(cx: &mut gpui::VisualTestContext, expected: &str) {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let strings = &cx.global::<Settings>().active.strings;
                let nodes = crate::ui::a11y_nodes(window);
                for key in [
                    "status.saveChanges",
                    "tabs.unsavedChanges",
                    "status.earlierVersion",
                    "status.allSaved",
                ] {
                    let shown = nodes.values().any(|node| {
                        node["aria"]["role"] == "Button"
                            && node["aria"]["label"] == strings.text(key)
                    });
                    assert_eq!(shown, key == expected, "{key}, expected {expected}");
                }
            });
        }
    }

    #[gpui::test]
    fn only_the_tab_showing_the_replaced_file_loses_saved(cx: &mut gpui::TestAppContext) {
        use crate::workspace::{document, session};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("status-replaced", cx);
        cx.simulate_accessibility_activation();
        let (path, old) = cx.update(|_, cx| {
            let viewer = view.read(cx);
            let grant = viewer.document.as_ref().unwrap().grant.clone();
            let shared = viewer.shared().unwrap().clone();
            session::register(&shared, cx);
            shared.update(cx, |doc, _| doc.adopt_grant(&grant));
            (grant.real.clone(), grant.fact())
        });
        let other = dir.join("other.pdf");
        std::fs::write(&other, b"%PDF-1.4\n%another file\n").unwrap();
        let new = crate::store::witness::path_fact(&other).unwrap().unwrap();
        cx.update(|_, cx| {
            document::replaced(&other, &old, cx);
            document::replaced(&path, &new, cx);
        });
        Viewer::assert_save_label(cx, "status.allSaved");
        std::fs::rename(other, &path).unwrap();
        cx.update(|_, cx| document::replaced(&path, &old, cx));
        Viewer::assert_save_label(cx, "status.earlierVersion");
        assert!(!cx.read(|cx| view.read(cx).unsaved(cx)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The change can be on the disk or not: "Saved" would be a guess.
    #[gpui::test]
    fn a_change_the_disk_did_not_confirm_is_not_called_saved(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("status-uncertain", cx);
        cx.simulate_accessibility_activation();
        let check = |cx: &mut gpui::VisualTestContext, key| {
            view.update(cx, |_, cx| cx.notify());
            Viewer::assert_save_label(cx, key);
        };
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        let path = dir.join("sample.pdf");
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path, Some(store));
        edits.import(vec![], &revision).unwrap();
        view.update(cx, |viewer, cx| {
            let shared = viewer.shared().unwrap().clone();
            shared.update(cx, |shared, _| shared.edits = Some(edits.clone()));
        });
        check(cx, "status.allSaved");

        let access = edits.lose_change_for_test(b"\n% changed\n%%EOF\n", &revision, true);
        check(cx, "tabs.unsavedChanges");
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.shows_unsaved(cx));
            assert!(!viewer.unsaved(cx), "a close asks no question about it");
        });
        access();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_status_names_the_action_in_every_language() {
        for index in 0..crate::shell::catalog::LANGUAGES.len() {
            let strings = Strings::new(index);
            for (kind, key) in [
                (SaveKind::Save, "toolbar.save"),
                (SaveKind::SaveAs, "toolbar.saveAs"),
                (SaveKind::NewCopy, "localPdf.saveCopy"),
                (SaveKind::Repair, "menu.repairAndSave"),
            ] {
                let (_, label, aria, tip) =
                    status_save_copy(SaveDotState::Failed, Some(kind), &strings);
                assert_ne!(strings.text(key), key);
                assert!(label.starts_with(strings.text(key)));
                assert!(label.contains(strings.text("status.saveFailed")));
                assert_eq!(aria, label);
                assert_eq!(tip, label);
            }
        }
    }

    #[test]
    fn failed_save_dot_stays_clickable_for_retry() {
        let save = Action::Reader(Command::Save);
        let clean = Focus {
            document: Some(1),
            pdf: true,
            editable: true,
            ..Default::default()
        };
        let failed = Focus {
            save_failed: true,
            ..clean
        };
        assert!(save.state(failed).enabled);
        assert!(
            save.state(Focus {
                dirty: true,
                ..clean
            })
            .enabled
        );
        assert!(!save.state(clean).enabled);
        for disabled in [
            Focus {
                saving: true,
                ..failed
            },
            Focus {
                busy: true,
                ..failed
            },
            Focus {
                editable: false,
                ..failed
            },
        ] {
            assert!(!save.state(disabled).enabled);
        }
    }

    #[test]
    fn status_bar_shows_full_file_path_and_no_file_open_on_settings_tab() {
        let strings = Strings::default();
        let path = std::path::Path::new("/Users/runner/work/_temp/fixtures/marked-two-page.pdf");
        assert_eq!(
            status_file_label(Some(path), false, "marked-two-page.pdf", &strings),
            "/Users/runner/work/_temp/fixtures/marked-two-page.pdf"
        );
        assert_eq!(
            status_file_label(Some(path), true, "marked-two-page.pdf", &strings),
            strings.text("status.noFileOpen")
        );
        assert_eq!(
            status_file_label(None, false, "", &strings),
            strings.text("status.noFileOpen")
        );
        assert_eq!(
            status_folder_label(true, &strings),
            strings.text("status.showInFolder")
        );
        assert_eq!(
            status_folder_label(false, &strings),
            strings.text("status.noFileOpen")
        );
        let (_, clean_label, clean_aria, clean_tip) =
            status_save_copy(SaveDotState::Clean, None, &strings);
        assert_eq!(clean_label, strings.text("status.saved"));
        assert_eq!(clean_aria, strings.text("status.allSaved"));
        assert_eq!(clean_tip, strings.text("status.allSaved"));
        let (_, dirty_label, dirty_aria, dirty_tip) =
            status_save_copy(SaveDotState::Dirty, None, &strings);
        assert_eq!(dirty_label, strings.text("status.saveChanges"));
        assert_eq!(dirty_aria, strings.text("status.saveChanges"));
        assert_eq!(dirty_tip, strings.text("status.unsavedChanges"));
        let (_, saving_label, saving_aria, saving_tip) =
            status_save_copy(SaveDotState::Saving, None, &strings);
        assert_eq!(saving_label, strings.text("status.savingChanges"));
        assert_eq!(saving_aria, strings.text("status.savingChanges"));
        assert_eq!(saving_tip, strings.text("status.savingChanges"));
        let (_, idle_label, idle_aria, idle_tip) =
            status_save_copy(SaveDotState::Idle, None, &strings);
        assert_eq!(idle_label, "");
        assert_eq!(idle_aria, strings.text("toolbar.save"));
        assert_eq!(idle_tip, "");
        assert_eq!(STATUSBAR_TOOLTIP_DELAY, Duration::from_millis(800));
        for dark in [false, true] {
            let theme = Theme::new(dark);
            assert_eq!(save_dot_tint(SaveDotState::Clean, theme), theme.muted);
            assert_eq!(save_dot_tint(SaveDotState::Saving, theme), theme.muted);
            assert_eq!(save_dot_tint(SaveDotState::Dirty, theme), theme.primary);
            assert_eq!(save_dot_tint(SaveDotState::Failed, theme), theme.error);
        }
    }

    #[gpui::test]
    fn status_bar_renders_all_update_states_and_preserves_focus(cx: &mut gpui::TestAppContext) {
        use crate::application::update::{StateSummary, test_support};

        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            test_support::install_mock(StateSummary::Idle, cx);

            // Focus the update status control while Idle.
            let focus = viewer.controls.update_status_focus.clone();
            window.focus(&focus, cx);
            let _ = viewer.status_bar(window, cx);
            assert!(focus.is_focused(window));

            for state in [
                StateSummary::Checking,
                StateSummary::Downloading {
                    version: "0.2.5".into(),
                    percent: 42,
                },
                StateSummary::Ready {
                    version: "0.2.5".into(),
                },
                StateSummary::Rechecking {
                    version: "0.2.5".into(),
                },
                StateSummary::Idle,
            ] {
                test_support::set_state(state, cx);
                let _ = viewer.status_bar(window, cx);
                assert!(
                    focus.is_focused(window),
                    "update status focus must survive state transitions"
                );
            }
        });
    }
}
