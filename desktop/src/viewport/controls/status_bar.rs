//! Stable-parity reader status bar (`PdfStatusBar.vue`, `usePageStatusBar.ts`,
//! `AppUpdateStatusItem.vue`): file reveal & path on the left; file size, zoom,
//! save state (saving -> failed -> dirty -> clean) with failed-save retry, and
//! app version / update pill on the right (C5, W44).
use super::{Action, Command, Origin, Settings, Status, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::workspace::document::{SaveFailure, SaveKind};
use crate::{
    application::update,
    shell::{
        catalog::Strings,
        commands, reveal,
        theme::{KeyboardControl, Theme},
    },
    ui::{TooltipExt as _, tokens},
};
use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, Role, SharedString, Window, div, prelude::*, px,
};
use std::time::Duration;

/// Stable's status-bar tooltip delay (`PdfStatusBar.vue`: `:delay-duration="800"`).
const STATUSBAR_TOOLTIP_DELAY: Duration = Duration::from_millis(800);

/// Stable's status-bar save indicator state (`TSaveDotState`), evaluated in
/// exact precedence order: `Saving` > `Failed` > `Dirty` > `Clean` > `Idle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveDotState {
    Idle,
    Saving,
    Failed,
    Dirty,
    Clean,
}

/// Resolves the save indicator state in Stable's precedence order (`usePageStatusBar.ts`):
/// a failed save outranks the dirty flag so an unwritten document stays visible
/// and clickable for retry even if the dirty flag cleared.
pub(crate) fn resolve_save_dot_state(
    has_pdf: bool,
    visual_pending: bool,
    saving: bool,
    save_failed: bool,
    dirty: bool,
) -> SaveDotState {
    if !has_pdf || visual_pending {
        return SaveDotState::Idle;
    }
    if saving {
        return SaveDotState::Saving;
    }
    if save_failed {
        return SaveDotState::Failed;
    }
    if dirty {
        return SaveDotState::Dirty;
    }
    SaveDotState::Clean
}

/// Formats a byte count using Stable's `formatBytes` rules (`app/utils/formatters.ts`).
pub(crate) fn format_bytes(bytes: u64, strings: &Strings) -> String {
    strings.format_bytes(bytes)
}

pub(in crate::viewport) fn revision_file_bytes(revision: &str) -> Option<u64> {
    revision.split('-').next()?.parse::<u64>().ok()
}

pub(super) fn save_dot_tint(state: SaveDotState, theme: Theme) -> gpui::Hsla {
    match state {
        SaveDotState::Saving | SaveDotState::Clean | SaveDotState::Idle => theme.muted,
        SaveDotState::Failed => theme.error,
        SaveDotState::Dirty => theme.primary,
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
    let (icon_name, label_key, aria_key, tooltip_key) = match state {
        SaveDotState::Saving => (
            "ph:circle-notch",
            "status.savingChanges",
            "status.savingChanges",
            "status.savingChanges",
        ),
        SaveDotState::Failed if failure.is_none() => (
            "ph:warning-circle",
            "status.saveFailed",
            "status.saveFailed",
            "status.saveFailed",
        ),
        SaveDotState::Failed => {
            // Lead with the action so a narrow status bar never hides the destination choice.
            let action = strings.text(match failure {
                // This one asks for a folder.
                Some(SaveKind::NewCopy) => "localPdf.saveCopy",
                _ => status_save_action(failure).descriptor().1,
            });
            let text = format!("{action} · {}", strings.text("status.saveFailed"));
            return ("ph:warning-circle", text.clone(), text.clone(), text);
        }
        SaveDotState::Dirty => (
            "ph:floppy-disk",
            "status.saveChanges",
            "status.saveChanges",
            "status.unsavedChanges",
        ),
        SaveDotState::Clean => (
            "ph:check",
            "status.saved",
            "status.allSaved",
            "status.allSaved",
        ),
        SaveDotState::Idle => unreachable!(),
    };
    (
        icon_name,
        strings.text(label_key).to_owned(),
        strings.text(aria_key).to_owned(),
        strings.text(tooltip_key).to_owned(),
    )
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

impl Viewer {
    fn status_save_target(
        &self,
        cx: &Context<Self>,
    ) -> (gpui::EntityId, Option<u64>, Option<SaveFailure>) {
        (
            cx.entity_id(),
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
    ) -> AnyElement {
        let focus = self.visual_focus_state(window, cx);
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let strings = active.strings.clone();
        let width = crate::ui::content_size(window).width;
        // PdfStatusBar.vue hides file and zoom metrics in the compact row.
        let compact = width <= px(640.);
        let show_save_label = width > px(800.);

        let is_start_tool = self.is_settings_page()
            || self.is_combine_page()
            || self.is_task_manager_page()
            || self.keeping_start_while_opening(cx);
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
                    .replace("{size}", &format_bytes(bytes, &strings)),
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
                .replace("{zoom}", &self.zoom_percent().to_string());
            metrics = metrics.child(divider(theme, scale)).child(
                div()
                    .id("status-zoom")
                    .debug_selector(|| "status-zoom".into())
                    .min_w(px(74. * scale))
                    .whitespace_nowrap()
                    .child(zoom_text),
            );
        }

        let save_state = resolve_save_dot_state(
            focus.pdf,
            visual_pending,
            focus.saving,
            focus.save_failed,
            self.shows_unsaved(cx) || focus.recognizing,
        );
        if save_state != SaveDotState::Idle {
            if has_metric {
                metrics = metrics.child(divider(theme, scale));
            }
            let target @ (pane, document, failed) = self.status_save_target(cx);
            let failure = failed
                .filter(|failed| {
                    failed
                        .owner
                        .is_some_and(|(view, id)| view == pane && Some(id) == document)
                })
                .map(|failed| failed.kind);
            let action = status_save_action(failure);
            let actionable = action.state(focus).enabled;
            let tint = save_dot_tint(save_state, theme);
            let (icon_name, label, aria_label, tooltip) =
                status_save_copy(save_state, failure, &strings);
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
                .when(show_save_label, |button| {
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
            if actionable {
                // GPUI can redraw the bar between mouse down and mouse up. Keep the
                // pressed target across that redraw, including a switch of active pane.
                let press = window
                    .use_keyed_state("status-save-press", cx, |_, _| std::cell::Cell::new(None));
                let down = press.clone();
                save_btn = save_btn
                    .keyboard_control(theme)
                    .control_states(theme.bar, false)
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        down.read(cx).set(Some(target));
                        window.prevent_default();
                    })
                    .on_click(cx.listener(move |viewer, event: &ClickEvent, window, cx| {
                        let pressed = press.read(cx).take();
                        if (matches!(event, ClickEvent::Mouse(_)) && pressed != Some(target))
                            || (failed.is_some() && failure.is_none())
                            || viewer.status_save_target(cx) != target
                        {
                            viewer.editor.feedback_key("status.saveFailed");
                            cx.notify();
                            return;
                        }
                        viewer.dispatch(action, Origin::StatusBar, document, window, cx);
                    }));
            } else {
                save_btn =
                    save_btn.a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
            }
            metrics =
                metrics.child(save_btn.app_tooltip_with(tooltip, "", "", STATUSBAR_TOOLTIP_DELAY));
            has_metric = true;
        }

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
            let is_idle = status.kind == update::StatusKind::Idle;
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

            if is_idle {
                let version_desc = strings
                    .text("about.version")
                    .replace("{version}", evb_updater::APP_VERSION);
                control = control
                    .aria_description(version_desc)
                    .child(label_el)
                    .child(icon_el);
            } else {
                control = control.child(icon_el).child(label_el);
                if let Some(percent) = status.percent_label {
                    control = control.child(
                        div()
                            .flex_none()
                            .min_w(px(30. * scale))
                            .text_right()
                            .whitespace_nowrap()
                            .child(percent),
                    );
                }
            }

            if let Some(action) = status.action {
                let shown = update::offer_frame(cx);
                let offer = update::offer(cx);
                control = control
                    .role(Role::Button)
                    .aria_label(SharedString::from(status.tooltip))
                    .keyboard_control(theme)
                    .control_states(
                        theme.bar.lifting(if is_idle { theme.text } else { tint }),
                        false,
                    )
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(
                        move |viewer, _: &ClickEvent, window, cx| match action {
                            update::StatusAction::Check => {
                                window.dispatch_action(Box::new(commands::CheckForUpdates), cx);
                            }
                            update::StatusAction::Download => {
                                update::perform_shown(offer, &shown, cx);
                            }
                            update::StatusAction::OpenReady => {
                                viewer.open_updates_dialog(window, cx);
                            }
                        },
                    ));
            } else {
                // Non-interactive status (checking / preparing / downloading /
                // restarting): keeps the same FocusHandle with tab_stop(false)
                // so focus stays anchored without entering the tab order, and
                // announces stage transitions only (never per percent tick).
                control = control
                    .message(
                        if status.announcement.is_some() {
                            Voice::Status
                        } else {
                            Voice::Quiet
                        },
                        status.announcement.unwrap_or(status.label),
                    )
                    .tab_stop(false);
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

        div()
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
            .child(metrics)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot_edit::PilotEdit;

    #[test]
    fn save_dot_precedence_matches_stable_saving_failed_dirty_clean() {
        // No PDF or visual pending -> Idle regardless of flags.
        assert_eq!(
            resolve_save_dot_state(false, false, true, true, true),
            SaveDotState::Idle
        );
        assert_eq!(
            resolve_save_dot_state(true, true, true, true, true),
            SaveDotState::Idle
        );
        // Saving outranks Failed and Dirty.
        assert_eq!(
            resolve_save_dot_state(true, false, true, true, true),
            SaveDotState::Saving
        );
        // Failed outranks Dirty AND stays visible even when dirty is false (C5 second review).
        assert_eq!(
            resolve_save_dot_state(true, false, false, true, true),
            SaveDotState::Failed
        );
        assert_eq!(
            resolve_save_dot_state(true, false, false, true, false),
            SaveDotState::Failed
        );
        // Dirty when not saving and not failed.
        assert_eq!(
            resolve_save_dot_state(true, false, false, false, true),
            SaveDotState::Dirty
        );
        // Clean otherwise.
        assert_eq!(
            resolve_save_dot_state(true, false, false, false, false),
            SaveDotState::Clean
        );
    }

    /// The change can be on the disk or not: "Saved" would be a guess.
    #[gpui::test]
    fn a_change_the_disk_did_not_confirm_is_not_called_saved(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("status-uncertain", cx);
        cx.simulate_accessibility_activation();
        let shown = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |_, cx| cx.notify());
                window.draw(cx).clear(cx);
                let strings = cx.global::<Settings>().active.strings.clone();
                let nodes = crate::ui::a11y_nodes(window);
                ["status.allSaved", "status.saveChanges"].map(|key| {
                    let label = strings.text(key);
                    nodes.values().any(|node| {
                        node["aria"]["role"] == "Button" && node["aria"]["label"] == label
                    })
                })
            })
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
        assert_eq!(shown(cx), [true, false]);

        let access = edits.lose_change_for_test(b"\n% changed\n%%EOF\n", &revision, true);
        assert_eq!(shown(cx), [false, true]);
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
        use crate::shell::commands::Focus;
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
    fn format_bytes_matches_stables_units_and_precision() {
        let strings = Strings::default();
        assert_eq!(format_bytes(512, &strings), "512 B");
        assert_eq!(format_bytes(1536, &strings), "1.50 KB");
        assert_eq!(format_bytes(12 * 1024, &strings), "12.0 KB");
        assert_eq!(format_bytes(2 * 1024 * 1024, &strings), "2.00 MB");
        let ru = Strings::new(crate::shell::catalog::language("ru"));
        assert_eq!(format_bytes(1638, &ru), "1,60 КБ");
        let fr = Strings::new(crate::shell::catalog::language("fr"));
        assert_eq!(format_bytes(1638, &fr), "1,60 Ko");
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
        use crate::application::update::{Origin, StateSummary, test_support};

        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            test_support::install_mock(StateSummary::Idle, cx);

            // Focus the update status control while Idle.
            let focus = viewer.controls.update_status_focus.clone();
            window.focus(&focus, cx);
            let _ = viewer.status_bar(window, cx);
            assert!(focus.is_focused(window));

            // Walk every state: focus handle stays valid and status_bar renders without panic.
            let states = [
                (StateSummary::Checking, Origin::Auto, false, false),
                (StateSummary::Checking, Origin::Manual, false, false),
                (
                    StateSummary::Available {
                        version: "0.1.638".into(),
                    },
                    Origin::Manual,
                    false,
                    false,
                ),
                (
                    StateSummary::Available {
                        version: "0.1.638".into(),
                    },
                    Origin::Manual,
                    true,
                    false,
                ),
                (
                    StateSummary::Downloading {
                        version: "0.1.638".into(),
                        percent: 0,
                    },
                    Origin::Manual,
                    false,
                    false,
                ),
                (
                    StateSummary::Downloading {
                        version: "0.1.638".into(),
                        percent: 42,
                    },
                    Origin::Manual,
                    false,
                    true,
                ),
                (
                    StateSummary::Ready {
                        version: "0.1.638".into(),
                    },
                    Origin::Manual,
                    false,
                    false,
                ),
                (
                    StateSummary::Held {
                        version: "0.1.638".into(),
                        key: "updates.restartHeldDescription",
                    },
                    Origin::Manual,
                    false,
                    false,
                ),
                (
                    StateSummary::Preserving {
                        version: "0.1.638".into(),
                    },
                    Origin::Manual,
                    false,
                    false,
                ),
                (
                    StateSummary::Rechecking {
                        version: "0.1.638".into(),
                    },
                    Origin::Manual,
                    false,
                    false,
                ),
                (
                    StateSummary::Exiting {
                        version: "0.1.638".into(),
                    },
                    Origin::Manual,
                    false,
                    false,
                ),
                (StateSummary::Suppressed, Origin::Manual, false, false),
                (StateSummary::Disabled, Origin::Manual, false, false),
            ];
            for (state, origin, download_failed, progress_seen) in states {
                test_support::set_state(state, cx);
                test_support::set_check_origin(origin, cx);
                test_support::set_download_failed(download_failed, cx);
                test_support::set_download_progress_seen(progress_seen, cx);
                let _ = viewer.status_bar(window, cx);
                assert!(
                    focus.is_focused(window),
                    "update status focus must survive state transitions"
                );
            }
        });
    }
}
