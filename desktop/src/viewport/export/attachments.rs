//! The Attachments tab of the sidebar: the files attached to the document, each to be saved alone or all
//! into a folder. Nothing here opens one.
use super::*;
use crate::output::attachments::{Attachments, Place, Saved};
use crate::ui::Button;
use gpui::uniform_list;
use gpui_component::{Disableable as _, Sizable as _};
use std::sync::Arc;

const ROW_HEIGHT: f32 = 48.0;
/// A longer ending is shortened with the rest of the name.
const MAX_ENDING: usize = 16;

/// The attached files by document view and revision.
pub(in crate::viewport) type Listed = ui::kept::Kept<(u64, Arc<str>), Attachments>;

impl Viewer {
    pub(in crate::viewport) fn has_attachments(&self) -> bool {
        let extras = self.document.as_ref().and_then(|doc| doc.document_extras());
        extras.is_some_and(|(files, _)| files)
    }

    fn attachments(&self) -> Option<&Listed> {
        Some(&self.tab.sidebar.as_ref()?.attachments)
    }

    fn read_attachments(&mut self, cx: &mut Context<Self>) {
        let (Some(doc), Some(listed)) = (&self.document, self.attachments()) else {
            return;
        };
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

    pub(in crate::viewport) fn attachments_element(
        &mut self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.read_attachments(cx);
        let active = &cx.global::<Settings>().active;
        let (theme, scale) = (Theme::new(active.dark), active.scale());
        let strings = active.strings.clone();
        let Some(list) = self.attachments().and_then(|listed| listed.shown()) else {
            return div().into_any_element();
        };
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
            Button::new("attachments-save-all")
                .outline()
                .small()
                .flex_none()
                .mx(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                .mt_2()
                .h(px(tokens::CONTROL_HEIGHT_SM * scale))
                .label(strings.text("sidebar.saveAttachments").to_owned())
                .disabled(self.exporting())
                .on_click(cx.listener(|viewer, _, _, cx| viewer.save_attachments(None, cx)))
        });
        let rows = uniform_list(
            "attachments-list",
            count,
            cx.processor(|viewer, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|at| viewer.attachment_row(at, cx))
                    .collect()
            }),
        );
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(note)
            .child(rows.flex_1())
            .children(all)
            .into_any_element()
    }

    fn attachment_row(&self, at: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let active = &cx.global::<Settings>().active;
        let (theme, scale) = (Theme::new(active.dark), active.scale());
        let file = self.attachments()?.shown()?.files.get(at)?;
        let name = file.name.clone();
        let size = file.size.map(|size| active.strings.format_bytes(size));
        let save = active.strings.text("toolbar.saveAs");
        let save = format!("{} {name}", save.trim_end_matches(['…', '.']));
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
            .child(
                div()
                    .id(("attachment-name", at))
                    .flex_1()
                    .min_w_0()
                    .text_size(ui::font_px(cx, tokens::FONT_SIZE_SM))
                    .text_color(theme.text)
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
                    .disabled(self.exporting())
                    .on_click(cx.listener(move |viewer, _, _, cx| {
                        viewer.save_attachments(Some(at), cx);
                    })),
            );
        Some(row.into_any_element())
    }

    /// Asks where, then saves the attached file at `one` of the list, or all of them.
    fn save_attachments(&mut self, one: Option<usize>, cx: &mut Context<Self>) {
        let Some(list) = self.attachments().and_then(|listed| listed.current()) else {
            return;
        };
        let wanted: Vec<_> = (1..)
            .zip(&list.files)
            .filter(|(place, _)| one.is_none_or(|one| one + 1 == *place as usize))
            .map(|(place, file)| (place, file.name.clone()))
            .collect();
        if self.exporting() || wanted.is_empty() {
            return;
        }
        let Some(source) = self.text_source(cx) else {
            self.open_error("errors.export.writeFailed", None, cx);
            return;
        };
        let document = self.export_document(cx);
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
                if viewer.export_document(cx) != document {
                    return None;
                }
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
        let seq = next_export_outcome_seq();
        let mut outcome = ExportOutcome {
            seq,
            line: String::new(),
            description: None,
            detail: None,
            warn: false,
            retry: None,
            reveal: None,
        };
        let event = match result {
            Ok(Some(Saved { mut paths, failed })) => {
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
        self.export.attached = Some(seq);
        self.export.outcome = Some(outcome);
        self.record(serde_json::json!({"event": "attachments-saved", "outcome": event}));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::output::{
        attachments::Attachment,
        tests::{local_source, pdf_with_attachments_and_metadata},
    };
    use std::fs;

    // Return one complete attachment, even when the caller asked for two.
    fn with_one_part() -> bool {
        if std::env::var_os("EVB_ONE_PART").is_some() {
            return true;
        }
        let dir = tempfile::tempdir().unwrap();
        let runner = dir.path().join("viewer-test");
        crate::test_exec::copy_executable(&std::env::current_exe().unwrap(), &runner);
        crate::test_exec::write_script(
            &dir.path().join(crate::engine::NO_TEST_ENGINE),
            r#"#!/usr/bin/env python3
import json, os, sys
req = json.loads(sys.stdin.readline())
assert req["job"]["options"]["operation"] == "attachedFiles"
out = "job/output"
os.makedirs(os.path.join(req["scratch"], "job"), exist_ok=True)
with open(os.path.join(req["scratch"], out), "wb") as f:
    f.write(b"payload")
print(json.dumps(dict(type="result", result=dict(output=out, report=dict(data=[dict(offset=0, length=7)])))))
"#,
        );
        let result = std::process::Command::new(runner)
            .args(["--exact", std::thread::current().name().unwrap()])
            .env("EVB_ONE_PART", "1")
            .env("TMPDIR", dir.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && stdout.contains("1 passed"),
            "{stdout} {}",
            String::from_utf8_lossy(&result.stderr)
        );
        false
    }

    #[test]
    fn missing_attachment_parts_are_reported() {
        if !with_one_part() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let book = dir.path().join("book.pdf");
        fs::write(&book, pdf_with_attachments_and_metadata()).unwrap();
        let saved = local_source(dir.path(), book)
            .save_attachments(
                Place::Folder(dir.path().into()),
                &[(1, "one".into()), (2, "two".into())],
                &Stop::default(),
                &Strings::default(),
                &mut |_, _| {},
            )
            .unwrap_or_else(|e| panic!("{}", e.diagnostic_text()))
            .unwrap();
        assert_eq!(fs::read(dir.path().join("one")).unwrap(), b"payload");
        assert_eq!(saved.failed, ["two"]);
    }

    #[gpui::test]
    fn attachment_chooser_belongs_to_the_open_document(cx: &mut gpui::TestAppContext) {
        use crate::workspace::{document::SharedDocument, session::Session};
        if !with_one_part() {
            return;
        }
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("attachment-switch", cx);
        cx.executor().allow_parking();
        let target = dir.join("one");
        let other = dir.join("other.pdf");
        fs::write(&other, b"%PDF-1.4\n").unwrap();
        cx.update(|_, cx| {
            cx.global_mut::<Session>().store =
                Some(crate::store::Store::open(&dir.join("store")).unwrap());
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_ref().unwrap();
                let key = (doc.id, doc.revision.clone());
                let pages = doc.pages.clone();
                viewer.sidebar_mut(cx).attachments.set_ready(
                    key,
                    Attachments {
                        files: vec![Attachment {
                            name: "one".into(),
                            size: None,
                        }],
                        damaged: false,
                    },
                );
                viewer.save_attachments(Some(0), cx);
                let shared =
                    cx.new(|cx| SharedDocument::new(other.clone(), "rev-2".into(), None, cx));
                let opened = cx
                    .global::<Session>()
                    .readers
                    .inert_pdf_pages(other.clone(), pages);
                viewer.set_owner(shared);
                viewer.accept(opened, cx);
                viewer.commit_open_for_test(cx);
            })
        });
        cx.simulate_new_path_selection(|_| Some(target.clone()));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.document.as_ref().unwrap().path, other);
            assert!(!viewer.exporting());
        });
        assert!(
            !target.exists(),
            "stale attachment: {:?}",
            fs::read(&target)
        );
        let _ = fs::remove_dir_all(dir);
    }
}
