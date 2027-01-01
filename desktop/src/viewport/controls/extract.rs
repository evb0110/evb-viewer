//! Extract to New PDF options dialog (#3578): tells the reader when
//! document-wide attachments or document metadata stay in the new file, and
//! offers checkboxes to leave either or both out before choosing the destination.

use super::{Dialog, Panel, Targets, Viewer};
use crate::{
    output::ExtractOptions,
    shell::settings::Settings,
    ui::{Checkbox, Dialog as ModalDialog, DialogButton, tokens},
};
use evb_ui::Look;
use gpui::{AnyElement, App, Context, Window, div, prelude::*, px};

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

pub(super) struct ExtractDialog {
    pub(super) targets: Targets,
    agent: Option<crate::viewport::agent::PageReceipt>,
    unknown: bool,
    pub(super) has_attachments: bool,
    pub(super) has_metadata: bool,
    pub(super) omit_attachments: bool,
    pub(super) omit_metadata: bool,
}

impl ExtractDialog {
    pub(super) fn options(&self) -> ExtractOptions {
        ExtractOptions {
            include_attachments: !(self.has_attachments && self.omit_attachments),
            include_metadata: !(self.has_metadata && self.omit_metadata),
        }
    }

    pub(super) fn count(&self) -> usize {
        self.has_attachments as usize + self.has_metadata as usize
    }

    pub(super) fn rows(&self) -> Vec<String> {
        let mut rows = Vec::new();
        if self.has_attachments {
            rows.push("extract-omit-attachments".into());
        }
        if self.has_metadata {
            rows.push("extract-omit-metadata".into());
        }
        rows.extend(["cancel".into(), "extract".into()]);
        rows
    }

    pub(super) fn toggle(&mut self, index: usize) {
        if index == 0 && self.has_attachments {
            self.omit_attachments = !self.omit_attachments;
        } else if index < self.count() {
            self.omit_metadata = !self.omit_metadata;
        }
    }

    fn description_key(&self) -> &'static str {
        if self.unknown {
            return "pageOps.extractUnknown";
        }
        match (self.has_attachments, self.has_metadata) {
            (true, true) => "pageOps.extractIncludesBoth",
            (true, false) => "pageOps.extractIncludesAttachments",
            _ => "pageOps.extractIncludesMetadata",
        }
    }
}

impl Viewer {
    /// Entry point for the reader's Extract Pages command: opens the options
    /// dialog when the document carries document-wide attachments or metadata,
    /// otherwise goes straight to the save picker.
    pub(in crate::viewport) fn request_extract_pages(
        &mut self,
        targets: Targets,
        agent: Option<crate::viewport::agent::PageReceipt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor.busy() || targets.pages.is_empty() {
            return;
        }
        let extras = self.document.as_ref().and_then(|doc| doc.document_extras());
        let (has_attachments, has_metadata) = extras.unwrap_or((true, true));
        if !has_attachments && !has_metadata {
            self.confirm_extraction(targets, ExtractOptions::default(), agent, window, cx);
            return;
        }
        self.show_panel(
            Panel::Extract(ExtractDialog {
                targets,
                agent,
                unknown: extras.is_none(),
                has_attachments,
                has_metadata,
                omit_attachments: false,
                omit_metadata: false,
            }),
            window,
            cx,
        );
    }

    pub(super) fn confirm_extract_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.controls.dialog.take() else {
            return;
        };
        window.focus(&dialog.previous, cx);
        let Panel::Extract(extract) = dialog.panel else {
            return;
        };
        let options = extract.options();
        self.confirm_extraction(extract.targets, options, extract.agent, window, cx);
    }

    fn confirm_extraction(
        &mut self,
        targets: Targets,
        options: ExtractOptions,
        agent: Option<crate::viewport::agent::PageReceipt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if agent.as_ref().is_some_and(|r| r.stale(self, cx)) {
            return;
        }
        self.confirm_pdf_copy(window, cx, move |viewer, accepted, _, cx| {
            if accepted {
                viewer.extract_pages_with_options(targets, options, agent, cx);
            }
        });
    }

    pub(super) fn extract_overlay(
        &self,
        dialog: &Dialog,
        extract: &ExtractDialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = cx.global::<Settings>();
        let scale = Look::of(cx).scale(window);
        let entity = cx.entity();
        let dismiss = {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            }
        };
        let confirm = {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| viewer.confirm_extract_dialog(window, cx))
            }
        };
        let track_bounds = {
            let entity = entity.clone();
            move |bounds, cx: &mut App| {
                entity.update(cx, |viewer, _| {
                    viewer.sidebar_bounds.insert("reader-dialog", bounds);
                })
            }
        };

        let mut checkboxes = div()
            .id("extract-dialog-body")
            .debug_selector(|| "extract-dialog-body".into())
            .flex()
            .flex_col()
            .gap(px(tokens::SPACE_5XL * scale));

        let keyboard = window.last_input_was_keyboard();
        for (index, (id, label, checked, _)) in [
            (
                "extract-omit-attachments",
                "pageOps.extractOmitAttachments",
                extract.omit_attachments,
                extract.has_attachments,
            ),
            (
                "extract-omit-metadata",
                "pageOps.extractOmitMetadata",
                extract.omit_metadata,
                extract.has_metadata,
            ),
        ]
        .into_iter()
        .filter(|row| row.3)
        .enumerate()
        {
            let entity = entity.clone();
            checkboxes = checkboxes.child(
                div()
                    .border_1()
                    .rounded_sm()
                    .border_color(if keyboard && dialog.selected == index {
                        crate::shell::theme::Theme::new(settings.active.dark).primary
                    } else {
                        gpui::transparent_black()
                    })
                    .child(Checkbox::new(id, checked).label(text(cx, label)).on_change(
                        move |_, window, cx| {
                            entity.update(cx, |viewer, cx| {
                                if let Some(Dialog {
                                    panel: Panel::Extract(state),
                                    selected,
                                    focus,
                                    ..
                                }) = &mut viewer.controls.dialog
                                {
                                    *selected = index;
                                    state.toggle(index);
                                    window.focus(focus, cx);
                                    cx.notify();
                                }
                            });
                        },
                    )),
            );
        }

        ModalDialog::new(&dialog.focus, text(cx, "pageOps.extractPages"))
            .body_description(format!(
                "{} {}",
                text(cx, extract.description_key()),
                text(cx, "pageOps.extractPageItems")
            ))
            .keyboard(false)
            .selected(
                dialog
                    .selected
                    .checked_sub(extract.count())
                    .filter(|_| keyboard),
            )
            .close_ring(false)
            .on_dismiss(text(cx, "common.close"), dismiss.clone())
            .on_bounds(track_bounds)
            .child(checkboxes)
            .button(DialogButton::ghost(text(cx, "common.cancel"), dismiss))
            .button(DialogButton::primary(
                text(cx, "pageOps.extractAction"),
                confirm,
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::commands::{Action, Origin};
    use crate::viewport::tab::tests::editable_tab;
    use gpui::{Modifiers, MouseButton};

    use crate::output::tests::pdf_with_attachments_and_metadata;

    fn set_catalog_extras(viewer: &mut Viewer, has_attachments: bool, has_metadata: bool) {
        let doc = viewer.document.as_mut().unwrap();
        let opened = crate::viewport::reader::Readers::default().inert_pdf_catalog(
            doc.path.clone(),
            doc.pages[0],
            serde_json::json!({
                "hasAttachments": has_attachments,
                "hasMetadata": has_metadata,
            }),
        );
        doc.reader = opened.reader;
    }

    #[gpui::test]
    fn bottom_of_spread_commands_follow_the_only_visible_leaf(cx: &mut gpui::TestAppContext) {
        use crate::viewport::{
            Zoom,
            tab::tests::{linked, operated},
        };
        use gpui::{Bounds, point, px, size};

        for rtl in [false, true] {
            let (tabs, cx) = linked(cx, "bottom-spread");
            let (dir, log) = cx.update(|window, cx| {
                let tabs = tabs.read(cx);
                let files = (tabs.dir.clone(), tabs.log.clone());
                for (view, action) in [
                    (tabs.a.clone(), Action::ExtractPages),
                    (tabs.b.clone(), Action::RotatePagesClockwise),
                ] {
                    view.update(cx, |v, cx| {
                        v.viewport = (800., 600.);
                        v.continuous = true;
                        v.view_mode = crate::layout::ViewMode::Facing;
                        v.right_to_left = Some(rtl);
                        v.zoom = Zoom::Manual(2.);
                        v.jump(1);
                        v.scroll_by(0., 10_000.);
                        v.fit(v.viewport, 1., cx);
                        assert_eq!(v.page_text(), "3");
                        assert_eq!(v.agent_tab(cx).current_page, Some(3));
                        v.prepare_rail(
                            Bounds::new(point(px(0.), px(0.)), size(px(240.), px(600.))),
                            1.,
                            cx,
                        );
                        assert_eq!(v.rail_followed_for_test(), 3);
                        v.run_action(action, Origin::Menu, window, cx);
                        if action == Action::ExtractPages {
                            let Panel::Extract(dialog) = &v.controls.dialog.as_ref().unwrap().panel
                            else {
                                panic!("expected extraction options");
                            };
                            assert_eq!(dialog.targets.pages, [2]);
                        }
                    });
                }
                files
            });
            assert_eq!(operated(&log, "tab-b"), [serde_json::json!([3])]);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    fn extract_dialog_explains_extras_offers_omit_toggles_and_skips_plain_documents(
        cx: &mut gpui::TestAppContext,
    ) {
        // 1. Opening Extract Pages on a document with attachments and metadata opens the dialog.
        let (tab_dir, view, cx) = editable_tab("extract-dialog-ui", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                crate::viewport::pages::select(&mut viewer.rail.selection, 1..=1);
                set_catalog_extras(viewer, true, true);
                viewer.run_action(Action::ExtractPages, Origin::Menu, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(view.read(cx).controls.dialog_kind(), Some("extract"));
            let tree = window.debug_a11y_tree_json().unwrap();
            let strings = &cx.global::<Settings>().active.strings;
            assert!(
                tree.contains(strings.text("pageOps.extractIncludesBoth")),
                "dialog must explain attachments and metadata stay: {tree}"
            );
            assert!(tree.contains(strings.text("pageOps.extractOmitAttachments")));
            assert!(tree.contains(strings.text("pageOps.extractOmitMetadata")));
            let Panel::Extract(state) = &view.read(cx).controls.dialog.as_ref().unwrap().panel
            else {
                panic!("expected extract dialog");
            };
            assert_eq!(
                state.options(),
                ExtractOptions {
                    include_attachments: true,
                    include_metadata: true,
                }
            );
        });

        cx.simulate_keystrokes("space tab space");
        cx.run_until_parked();
        cx.read(|cx| {
            let Panel::Extract(state) = &view.read(cx).controls.dialog.as_ref().unwrap().panel
            else {
                panic!()
            };
            assert!(!state.options().include_attachments && !state.options().include_metadata);
        });
        cx.simulate_keystrokes("space shift-tab space");
        cx.run_until_parked();
        // 2. Clicking both checkboxes opts out of attachments and metadata.
        for selector in ["extract-omit-attachments", "extract-omit-metadata"] {
            let at = cx.debug_bounds(selector).expect(selector).center();
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        }
        let chosen_options = cx.read(|cx| {
            let Panel::Extract(state) = &view.read(cx).controls.dialog.as_ref().unwrap().panel
            else {
                panic!("expected extract dialog");
            };
            state.options()
        });
        assert_eq!(
            chosen_options,
            ExtractOptions {
                include_attachments: false,
                include_metadata: false,
            }
        );

        // 3. Attachments-only and metadata-only documents show only the matching copy and toggle.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.dismiss(window, cx);
                set_catalog_extras(viewer, true, false);
                viewer.run_action(Action::ExtractPages, Origin::Menu, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            let strings = &cx.global::<Settings>().active.strings;
            assert!(tree.contains(strings.text("pageOps.extractIncludesAttachments")));
            assert!(tree.contains(strings.text("pageOps.extractOmitAttachments")));
            assert!(!tree.contains(strings.text("pageOps.extractOmitMetadata")));
        });

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.dismiss(window, cx);
                set_catalog_extras(viewer, false, true);
                viewer.run_action(Action::ExtractPages, Origin::Menu, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            let strings = &cx.global::<Settings>().active.strings;
            assert!(tree.contains(strings.text("pageOps.extractIncludesMetadata")));
            assert!(!tree.contains(strings.text("pageOps.extractOmitAttachments")));
            assert!(tree.contains(strings.text("pageOps.extractOmitMetadata")));
        });

        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        cx.read(|cx| {
            let Panel::Extract(state) = &view.read(cx).controls.dialog.as_ref().unwrap().panel
            else {
                panic!()
            };
            assert!(state.options().include_attachments && !state.options().include_metadata);
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.read(
            |cx| view.read(cx).controls.dialog.is_none() && !view.read(cx).controls.picking()
        ));
        // 4. Plain document with neither attachments nor metadata skips the dialog.
        cx.update(|window, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&tab_dir.join("profile")).unwrap());
            view.update(cx, |viewer, cx| {
                viewer.dismiss(window, cx);
                set_catalog_extras(viewer, false, false);
                viewer.run_action(Action::ExtractPages, Origin::Menu, window, cx);
            });
        });
        assert_eq!(cx.read(|cx| view.read(cx).controls.dialog_kind()), None);
        assert!(cx.read(|cx| view.read(cx).controls.picking()));

        let _ = std::fs::remove_dir_all(tab_dir);
    }

    #[gpui::test]
    fn protected_extract_asks_for_copy_only_before_the_picker(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("protected-extract", cx);
        cx.update(|_, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store =
                Some(crate::store::Store::open(&dir.join("profile")).unwrap());
        });
        view.update_in(cx, |viewer, _, cx| {
            viewer
                .shared()
                .unwrap()
                .update(cx, |doc, _| doc.protected = true);
            set_catalog_extras(viewer, false, false);
        });
        for (answer, picker) in [(1, false), (2, true)] {
            view.update_in(cx, |viewer, w, cx| {
                viewer.request_extract_pages(viewer.page_targets(), None, w, cx);
                assert_eq!(
                    viewer.unprotected_rows(),
                    ["dont-show:false", "cancel", "continue", "close"]
                );
                viewer.activate_row(answer, w, cx);
            });
            cx.run_until_parked();
            assert_eq!(cx.did_prompt_for_new_path(), picker);
        }
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                view.read(cx)
                    .shared()
                    .unwrap()
                    .read(cx)
                    .asks_before_save(false, cx)
            )
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn extract_source_reports_and_strips_extras_through_real_engine() {
        let dir = crate::store::testing::scratch("extract-extras-engine");
        let source_path = dir.join("extras.pdf");
        std::fs::write(&source_path, pdf_with_attachments_and_metadata()).unwrap();

        let catalog = crate::engine::read_pdf_catalog(&source_path).unwrap();
        assert!(catalog.has_attachments);
        assert!(catalog.has_metadata);

        let source = crate::output::Source {
            preview: None,
            originals: Vec::new(),
            grant: crate::application::grant::Grant::acquire(source_path.clone()).unwrap(),
            destination: source_path.clone(),
            lease: None,
            edits: None,
            components: None,
            total: 2,
            owner: 22,
            store: crate::store::Store::open(&dir.join("profile")).unwrap(),
        };
        let strings = crate::shell::catalog::Strings::default();
        let stop = crate::jobs::Stop::default();

        for (include_attachments, include_metadata) in [(true, false), (false, true)] {
            let path = dir.join(format!("all-{include_metadata}.pdf"));
            let copy = source
                .choose_copy(std::time::SystemTime::now(), path.clone(), &strings)
                .unwrap();
            source
                .extract(
                    vec![0, 1],
                    ExtractOptions {
                        include_attachments,
                        include_metadata,
                    },
                    copy,
                    &strings,
                    &stop,
                )
                .unwrap();
            let reopened = crate::engine::read_pdf_catalog(&path).unwrap();
            assert_eq!(reopened.has_attachments, include_attachments);
            assert_eq!(reopened.has_metadata, include_metadata);
        }

        let kept_path = dir.join("kept.pdf");
        let kept_copy = source
            .choose_copy(std::time::SystemTime::now(), kept_path.clone(), &strings)
            .unwrap();
        source
            .extract(
                vec![0],
                ExtractOptions::default(),
                kept_copy,
                &strings,
                &stop,
            )
            .unwrap();
        let kept_bytes = std::fs::read(&kept_path).unwrap();
        assert!(
            kept_bytes
                .windows(b"SECRET_ATTACHMENT_DESKTOP_3578".len())
                .any(|w| w == b"SECRET_ATTACHMENT_DESKTOP_3578")
        );
        assert!(
            kept_bytes
                .windows(b"SECRET_XMP_DESKTOP_3578".len())
                .any(|w| w == b"SECRET_XMP_DESKTOP_3578")
        );

        let stripped_path = dir.join("stripped.pdf");
        let stripped_copy = source
            .choose_copy(
                std::time::SystemTime::now(),
                stripped_path.clone(),
                &strings,
            )
            .unwrap();
        source
            .extract(
                vec![0],
                ExtractOptions {
                    include_attachments: false,
                    include_metadata: false,
                },
                stripped_copy,
                &strings,
                &stop,
            )
            .unwrap();
        let stripped_bytes = std::fs::read(&stripped_path).unwrap();
        assert!(
            !stripped_bytes
                .windows(b"SECRET_ATTACHMENT_DESKTOP_3578".len())
                .any(|w| w == b"SECRET_ATTACHMENT_DESKTOP_3578"),
            "opted-out attachments must not remain in extracted PDF"
        );
        assert!(
            !stripped_bytes
                .windows(b"SECRET_XMP_DESKTOP_3578".len())
                .any(|w| w == b"SECRET_XMP_DESKTOP_3578"),
            "opted-out XMP metadata must not remain in extracted PDF"
        );
        assert!(
            !stripped_bytes
                .windows(b"Secret Title".len())
                .any(|w| w == b"Secret Title"),
            "opted-out /Info metadata must not remain in extracted PDF"
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
