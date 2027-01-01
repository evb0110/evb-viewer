//! The Attachments tab of the sidebar: the files attached to the document, each to be saved alone or all
//! into a folder. Nothing here opens one.
use super::*;
use crate::output::attachments::{Attachments, Place, Saved, save_label};
use crate::ui::{Button, Press};
use evb_ui::Look;
use gpui::{Role, SharedString, uniform_list};
use std::sync::Arc;

const ROW_HEIGHT: f32 = 48.0;
/// A longer ending is shortened with the rest of the name.
const MAX_ENDING: usize = 16;

/// The attached files by document view and revision.
pub(in crate::viewport) type Listed = ui::kept::Kept<(u64, Arc<str>), Attachments>;

impl Viewer {
    /// The catalog names them, or a page has a paper clip.
    pub(in crate::viewport) fn has_attachments(&self, cx: &gpui::App) -> bool {
        let extras = self.document.as_ref().and_then(|doc| doc.document_extras());
        extras.is_some_and(|(files, _)| files)
            || self.shared().is_some_and(|doc| {
                let read = doc.read(cx).inventory();
                read.is_some_and(|read| read.paper_clips)
            })
    }

    fn savable_attachments(&self) -> Option<&Attachments> {
        self.tab
            .sidebar
            .as_ref()?
            .attachments
            .current()
            .filter(|_| !self.exporting())
    }

    fn read_attachments(&mut self, cx: &mut Context<Self>) {
        let (Some(doc), Some(sidebar)) = (&self.document, &self.tab.sidebar) else {
            return;
        };
        let listed = &sidebar.attachments;
        let key = (doc.id, doc.revision.clone());
        if listed.wanted_key().or(listed.shown_key()) == Some(&key) {
            return;
        }
        let Some(source) = self.text_source(cx) else {
            return;
        };
        let executor = cx.background_executor().clone();
        let Some(sidebar) = self.tab.sidebar.as_mut() else {
            return;
        };
        sidebar.attachments.load_async(
            key,
            cx,
            |viewer: &mut Viewer| Some(&mut viewer.tab.sidebar.as_mut()?.attachments),
            move || async move {
                let path = source.grant.path.clone();
                files::run(path, &executor, move || source.attachments()).await
            },
            |_, _, read, _| {
                read.unwrap_or_else(|error| {
                    crate::app_log::error(&format!("cannot list attached files: {error}"));
                    Attachments {
                        files: Vec::new(),
                        damaged: true,
                    }
                })
            },
        );
    }

    /// Makes paper clips, and links to and names of attached files, save them once the list is here.
    pub(in crate::viewport) fn link_attachments(&mut self, cx: &mut Context<Self>) {
        if !self.has_attachments(cx) {
            return;
        }
        self.sidebar_mut(cx);
        self.read_attachments(cx);
        if let Some(list) = self
            .tab
            .sidebar
            .as_ref()
            .unwrap()
            .attachments
            .current_entry()
            && let Some(doc) = &mut self.document
            && *list.0 == (doc.id, doc.revision.clone())
        {
            doc.text.link_files(&list.1.files);
        }
    }

    pub(in crate::viewport) fn attachments_element(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.read_attachments(cx);
        let active = &cx.global::<Settings>().active;
        let (theme, scale) = (Theme::new(active.dark), Look::of(cx).scale(window));
        let strings = active.strings.clone();
        let sidebar = self.tab.sidebar.as_ref().unwrap();
        let Some(list) = sidebar.attachments.shown() else {
            return div()
                .id("attachments-loading")
                .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                .text_color(theme.muted)
                .when(sidebar.attachments.waiting_shown(), |d| {
                    let text = strings.text("common.loading").to_owned();
                    d.message(Voice::Status, text.clone()).child(text)
                })
                .into_any_element();
        };
        let disabled = self.exporting() || sidebar.attachments.controls_dimmed();
        let count = list.files.len();
        let note = list.damaged.then(|| {
            div()
                .flex_none()
                .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                .py_2()
                .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                .text_color(theme.muted)
                .child(strings.text("sidebar.attachmentsDamaged").to_owned())
        });
        let all = (count > 1).then(|| {
            div()
                .flex()
                .mx(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                .mt_2()
                .child(
                    Button::outline(
                        "attachments-save-all",
                        strings.text("sidebar.saveAttachments").to_owned(),
                        theme,
                        scale,
                    )
                    .wide()
                    .press(Press::when(
                        !disabled,
                        cx.listener(|viewer, _, _, cx| viewer.save_attachments(None, cx)),
                    )),
                )
        });
        let scroll = sidebar.attachments_scroll.clone();
        let rows = uniform_list(
            "attachments-list",
            count,
            cx.processor(move |viewer, range: std::ops::Range<usize>, window, cx| {
                range
                    .filter_map(|at| viewer.attachment_row(at, disabled, window, cx))
                    .collect()
            }),
        );
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(note)
            .child(rows.flex_1().track_scroll(&scroll))
            .child(ui::list_bar(&scroll))
            .children(all)
            .into_any_element()
    }

    fn attachment_row(
        &self,
        at: usize,
        disabled: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active = &cx.global::<Settings>().active;
        let (theme, scale) = (Theme::new(active.dark), Look::of(cx).scale(window));
        let list = self.tab.sidebar.as_ref()?.attachments.shown()?;
        let file = list.files.get(at)?;
        let name = file.name.clone();
        let size = file.size.map(|size| active.strings.format_bytes(size));
        let save = save_label(&name, &active.strings);
        // The ending says what a file is. It stays in view however long the name is.
        let ending = name.rfind('.').filter(|dot| name.len() - dot <= MAX_ENDING);
        let (stem, ending) = name.split_at(ending.unwrap_or(name.len()));
        let shown = div()
            .flex()
            .min_w_0()
            .child(div().min_w_0().truncate().child(stem.to_owned()))
            .child(div().flex_none().child(ending.to_owned()));
        let row = div()
            .id(("attachment", at))
            .role(Role::ListItem)
            .aria_label(SharedString::from(name.clone()))
            .flex()
            .w_full()
            .items_center()
            .gap_2()
            .h(px(ROW_HEIGHT * scale))
            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
            .pr(px(
                (tokens::SIDEBAR_ROW_PADDING_INLINE * scale).max(ui::Scrollbar::width())
            ))
            .child(
                div()
                    .id(("attachment-name", at))
                    .flex_1()
                    .min_w_0()
                    .text_size(ui::font_px(cx, tokens::FONT_SIZE_SM))
                    .text_color(if disabled { theme.muted } else { theme.text })
                    .app_tooltip(name.clone(), "")
                    .child(shown)
                    .children(size.map(|size| {
                        div()
                            .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                            .text_color(theme.muted)
                            .child(size)
                    })),
            )
            .child(
                ui::IconButton::new(("attachment-save", at), "ph:download-simple", save)
                    .size(px(tokens::CONTROL_HEIGHT_SM * scale))
                    .press(Press::when(
                        !disabled,
                        cx.listener(move |viewer, _, _, cx| viewer.save_attachments(Some(at), cx)),
                    )),
            );
        Some(row.into_any_element())
    }

    /// Asks where, then saves the attached file at `one` of the list, or all of them.
    pub(in crate::viewport) fn save_attachments(
        &mut self,
        one: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(list) = self.savable_attachments() else {
            return;
        };
        let wanted: Vec<_> = (1..)
            .zip(&list.files)
            .filter(|(place, _)| one.is_none_or(|one| one + 1 == *place as usize))
            .map(|(place, file)| (place, file.name.clone()))
            .collect();
        if wanted.is_empty() {
            return;
        }
        let Some(source) = self.text_source(cx) else {
            self.open_error("errors.export.writeFailed", None, cx);
            return;
        };
        let folder = output::folder(&source.destination);
        let file = one.map(|_| cx.prompt_for_new_path(&folder, Some(&wanted[0].1)));
        let folder = one.is_none().then(|| {
            cx.prompt_for_paths(gpui::PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: None,
            })
        });
        self.controls.set_picker(true);
        self.export.outcome = None;
        cx.notify();
        let owner = source.owner;
        let total = if one.is_some() {
            0
        } else {
            wanted.len() as u32
        };
        let strings = cx.global::<Settings>().active.strings.clone();
        self.export._task = Some(cx.spawn(async move |viewer, cx| {
            let place = match (file, folder) {
                (Some(file), _) => file.await.map(|chosen| {
                    chosen.map(|path| path.map(|path| Place::File(path, SystemTime::now())))
                }),
                (_, Some(folder)) => folder.await.map(|chosen| {
                    chosen.map(|paths| paths.and_then(|mut paths| paths.pop()).map(Place::Folder))
                }),
                _ => return,
            };
            let stop = Stop::default();
            let started = viewer.update(cx, |viewer, cx| {
                viewer.controls.set_picker(false);
                cx.notify();
                match place {
                    Ok(Ok(Some(place))) if !viewer.exporting() => {
                        let running = Running::Attachments(stop.clone());
                        viewer.export.running = Some((running, 0, total));
                        Some(place)
                    }
                    Ok(Ok(_)) => None,
                    _ => {
                        viewer.open_error("errors.export.writeFailed", None, cx);
                        None
                    }
                }
            });
            let Ok(Some(place)) = started else {
                return;
            };
            let (tell, rx) = progress_for(stop.run(), false);
            let (cancel, words) = (stop.clone(), strings.clone());
            let lane = place.path().to_owned();
            let work = stop.file(files::run(lane, cx.background_executor(), move || {
                source.save_attachments(place, &wanted, &cancel, &words, &mut |done, _| {
                    tell(done, total)
                })
            }));
            let progress = report_progress(viewer.clone(), cx.clone(), rx);
            let (result, ()) = futures::join!(work, progress);
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.export.running = None;
                if viewer.shared().is_some_and(|doc| doc.read(cx).key == owner) {
                    viewer.attachments_saved(result.unwrap_or(Ok(None)), &strings);
                }
                cx.notify();
            });
        }));
    }

    fn attachments_saved(
        &mut self,
        result: Result<Option<Saved>, output::OutputNotice>,
        strings: &Strings,
    ) {
        let mut outcome = ExportOutcome::plain(String::new(), false);
        let event = match result {
            Ok(Some(Saved {
                mut paths,
                failed,
                lost_rights,
            })) => {
                let count = paths.len().to_string();
                outcome.line = fill(
                    strings.text("sidebar.attachmentsSaved"),
                    &[("count", count)],
                );
                outcome.warn = !failed.is_empty();
                outcome.description = outcome.warn.then(|| {
                    let names = failed.join(", ");
                    fill(
                        strings.text("sidebar.attachmentsNotSaved"),
                        &[("names", names)],
                    )
                });
                outcome.warn_about_rights(lost_rights, strings);
                outcome.reveal = (!paths.is_empty()).then(|| paths.swap_remove(0));
                "saved"
            }
            Ok(None) => {
                outcome.line = format!(
                    "{} · {}",
                    strings.text("sidebar.attachments"),
                    strings.text("annotations.replyStatus.cancelled")
                );
                "cancelled"
            }
            Err(notice) => {
                let detail = notice.diagnostic_text();
                crate::app_log::error(&format!("saving attached files failed: {detail}"));
                (outcome.line, outcome.detail) = (notice.line, notice.detail);
                outcome.warn = true;
                "failed"
            }
        };
        self.export.attached = Some(outcome.seq);
        self.export.outcome = Some(outcome);
        self.record(serde_json::json!({"event": "attachments-saved", "outcome": event}));
    }
}
