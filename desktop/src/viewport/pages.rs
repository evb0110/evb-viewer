//! Page operations from a view (M18, section 9.2): the page list's selection, the commands that act on
//! it (Electron's page context menu and selection bar), and the reading position each view keeps through
//! an operation's page-identity delta. The operation itself belongs to the shared document.
use super::{Source, Viewer};
use crate::{
    engine::Error,
    history::pages::PageMap,
    layout::PageBox,
    pilot_edit::{Margins, PageOp, Paged, extract_name},
    shell::settings::Settings,
};
use gpui::{Context, Modifiers, PathPromptOptions};
use serde_json::json;
use std::{collections::BTreeSet, path::Path, sync::Arc};

/// The page list's selection: one-based pages, and the page a Shift range starts from.
#[derive(Default)]
pub(super) struct Selection {
    pub pages: BTreeSet<usize>,
    anchor: Option<usize>,
}

impl Selection {
    /// A click on `page` of `count` with `modifiers`: the platform's primary modifier toggles it, Shift
    /// takes the range from the last page clicked, a plain click selects nothing (it goes to the page).
    pub fn click(&mut self, page: usize, modifiers: Modifiers) {
        let toggle = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control
        };
        if modifiers.shift {
            let from = self.anchor.unwrap_or(page);
            self.pages = (from.min(page)..=from.max(page)).collect();
        } else if toggle {
            if !self.pages.remove(&page) {
                self.pages.insert(page);
            }
            self.anchor = Some(page);
        } else {
            self.pages.clear();
            self.anchor = Some(page);
        }
    }
}

fn text(cx: &gpui::App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

impl Viewer {
    /// The zero-based pages a page command acts on: the page list's selection, else the current page.
    pub(super) fn page_targets(&self) -> Vec<u32> {
        let count = self.pages().len();
        let selected: Vec<u32> = self
            .rail
            .selection
            .pages
            .iter()
            .filter(|page| (1..=count).contains(*page))
            .map(|page| *page as u32 - 1)
            .collect();
        if selected.is_empty() && count > 0 {
            vec![self.page.clamp(1, count) as u32 - 1]
        } else {
            selected
        }
    }

    fn pdf_pages(&self) -> Option<Arc<[PageBox]>> {
        let document = self.document.as_ref()?;
        matches!(document.source, Source::Pdf(_)).then(|| document.pages.as_slice().into())
    }

    /// Runs `op` through the shared document; every view reads the result where its pages went.
    pub(super) fn run_page_op(&mut self, op: PageOp, cx: &mut Context<Self>) {
        if self.editor.blocked() {
            return;
        }
        let (Some(shared), Some(pages)) = (self.shared().cloned(), self.pdf_pages()) else {
            return;
        };
        let name = op.name();
        let id = self.document.as_ref().map(|doc| doc.id);
        self.record(json!({"event": "page-operation", "operation": name}));
        let started = shared.update(cx, |shared, cx| shared.run_pages(op, pages, cx));
        let task = match started {
            Ok(task) => task,
            Err(error) => {
                self.page_op_failed(name, &error, cx);
                return;
            }
        };
        self.editor.feedback_key("pageOps.operationInProgress");
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.document.as_ref().map(|doc| doc.id) != id && result.is_err() {
                    return;
                }
                match result {
                    Ok(Paged::Done) => {
                        // Rotated, cropped and moved pages are the same pages; others are gone or new.
                        if matches!(name, "delete" | "insert") {
                            viewer.rail.selection = Selection::default();
                        }
                        viewer.editor.feedback_key("");
                        viewer.record(json!({"event": "page-operation-done", "operation": name}));
                    }
                    Ok(Paged::Unchanged) => {
                        viewer.editor.feedback_key("");
                        viewer.record(
                            json!({"event": "page-operation-unchanged", "operation": name}),
                        );
                    }
                    Err(error) => viewer.page_op_failed(name, &error, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn page_op_failed(&mut self, name: &'static str, error: &Error, cx: &mut Context<Self>) {
        let key = match error.code.as_str() {
            // A refusal names its catalog key.
            "busy" if error.message == "errors.pageOps.prepare" => Some("errors.pageOps.prepare"),
            "busy" => Some("pageOps.operationInProgress"),
            "note" | "revision" | "extract" => None,
            _ if error.message.contains("Cannot delete all pages") => {
                Some("errors.pageOps.deleteAll")
            }
            _ => Some(match name {
                "rotate" => "errors.pageOps.rotate",
                "delete" => "errors.pageOps.delete",
                "reorder" => "errors.pageOps.reorder",
                "insert" => "errors.pageOps.insertFile",
                "crop" => "errors.pageOps.crop",
                "removeCrop" => "errors.pageOps.removeCrop",
                _ => "errors.pageOps.extract",
            }),
        };
        match key {
            Some(key) => self.editor.feedback_key(key),
            None => self.editor.feedback(error.message.clone()),
        }
        self.record(json!({"event": "page-operation-refused", "operation": name,
            "code": error.code}));
        cx.notify();
    }

    pub(super) fn rotate_pages(&mut self, clockwise: bool, cx: &mut Context<Self>) {
        let pages = self.page_targets();
        let angle = if clockwise { 90 } else { 270 };
        self.run_page_op(PageOp::Rotate { pages, angle }, cx);
    }

    pub(super) fn delete_pages(&mut self, cx: &mut Context<Self>) {
        let pages = self.page_targets();
        self.run_page_op(PageOp::Delete { pages }, cx);
    }

    /// Moves the targets one place up or down, as Alt+Up and Alt+Down in the page list do. A selection
    /// already at the edge stays.
    pub(super) fn move_pages_by(&mut self, down: bool, cx: &mut Context<Self>) {
        let pages = self.page_targets();
        let count = self.pages().len() as u32;
        let (Some(&first), Some(&last)) = (pages.first(), pages.last()) else {
            return;
        };
        let insert_at = if down {
            if last + 1 >= count {
                return;
            }
            last + 2
        } else {
            if first == 0 {
                return;
            }
            first - 1
        };
        // They land together: one-based from the page before the first, or after the page after the last.
        let start = if down {
            last as usize + 3 - pages.len()
        } else {
            first as usize
        };
        let moved: BTreeSet<usize> = (start..start + pages.len()).collect();
        let selected = !self.rail.selection.pages.is_empty();
        self.run_page_op(PageOp::Move { pages, insert_at }, cx);
        // The moved pages stay selected where they land, so the next press moves them again; the
        // current page follows by itself.
        if selected {
            self.rail.selection.pages = moved;
        }
    }

    /// A drag in the page list dropped the targets before original page `insert_at` (zero-based).
    pub(super) fn drop_pages(&mut self, pages: Vec<u32>, insert_at: u32, cx: &mut Context<Self>) {
        let unchanged = PageMap::move_pages(self.pages().len() as u32, &pages, insert_at)
            .is_ok_and(|map| map == PageMap::identity(self.pages().len() as u32));
        if !unchanged {
            self.run_page_op(PageOp::Move { pages, insert_at }, cx);
        }
    }

    pub(super) fn crop_pages(
        &mut self,
        pages: Vec<u32>,
        margins: Option<Margins>,
        cx: &mut Context<Self>,
    ) {
        let op = match margins {
            Some(margins) => PageOp::Crop { pages, margins },
            None => PageOp::RemoveCrop { pages },
        };
        self.run_page_op(op, cx);
    }

    /// Insert Pages Before or After: a PDF from the picker goes before the first target or after the
    /// last one.
    pub(super) fn insert_pages(&mut self, before: bool, cx: &mut Context<Self>) {
        let pages = self.page_targets();
        let after = if before {
            pages.first().copied().unwrap_or(0)
        } else {
            pages.last().map_or(0, |page| page + 1)
        };
        self.insert_pages_at(after, before, cx);
    }

    /// A PDF from the picker goes in after the first `after` pages.
    pub(super) fn insert_pages_at(&mut self, after: u32, before: bool, cx: &mut Context<Self>) {
        if self.editor.blocked() {
            return;
        }
        let prompt = text(
            cx,
            if before {
                "pageOps.insertBefore"
            } else {
                "pageOps.insertAfter"
            },
        );
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            // PDFs, DjVu and images, made into one PDF first when they are not a single PDF (3b).
            multiple: true,
            prompt: Some(prompt.into()),
        });
        self.controls.set_picker(true);
        let id = self.document.as_ref().map(|doc| doc.id);
        cx.spawn(async move |this, cx| {
            let outcome = response.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.controls.set_picker(false);
                if viewer.document.as_ref().map(|doc| doc.id) != id {
                    return;
                }
                match outcome {
                    Ok(Ok(Some(sources)))
                        if !sources.is_empty()
                            && sources
                                .iter()
                                .all(|path| crate::pilot_edit::combine::combinable(path)) =>
                    {
                        viewer.run_page_op(PageOp::Insert { after, sources }, cx);
                    }
                    Ok(Ok(None)) => {}
                    _ => viewer.page_op_failed("insert", &Error::new("dialog", ""), cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Extract to New PDF: the targets, with the unsaved edits, into a file the picker names. The
    /// document is not changed.
    pub(super) fn extract_pages(&mut self, cx: &mut Context<Self>) {
        if self.editor.blocked() {
            return;
        }
        let (Some(shared), Some(source)) = (self.shared().cloned(), self.output_source(cx)) else {
            self.page_op_failed("extract", &Error::new("busy", "errors.pageOps.prepare"), cx);
            return;
        };
        let pages = self.page_targets();
        let directory = source
            .destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_owned();
        let name = extract_name(&source.destination, &pages);
        let destination = cx.prompt_for_new_path(&directory, Some(&name));
        self.controls.set_picker(true);
        let id = self.document.as_ref().map(|doc| doc.id);
        cx.spawn(async move |this, cx| {
            let choice = destination.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.controls.set_picker(false);
                if viewer.document.as_ref().map(|doc| doc.id) != id {
                    return;
                }
                let destination = match choice {
                    Ok(Ok(Some(path))) => path,
                    Ok(Ok(None)) => {
                        viewer.record(json!({"event": "extract-cancelled"}));
                        return;
                    }
                    _ => {
                        viewer.page_op_failed("extract", &Error::new("dialog", ""), cx);
                        return;
                    }
                };
                let started = shared.update(cx, |shared, cx| {
                    shared.extract(pages, destination, source, cx)
                });
                let task = match started {
                    Ok(task) => task,
                    Err(error) => return viewer.page_op_failed("extract", &error, cx),
                };
                viewer.editor.feedback_key("pageOps.operationInProgress");
                cx.spawn(async move |this, cx| {
                    let written = task.await;
                    let _ = this.update(cx, |viewer, cx| {
                        match written {
                            Ok(path) => {
                                let name = path
                                    .file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                viewer.editor.feedback(name);
                                viewer.record(json!({"event": "pages-extracted"}));
                            }
                            Err(error) => viewer.page_op_failed("extract", &error, cx),
                        }
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn platform() -> Modifiers {
        if cfg!(target_os = "macos") {
            Modifiers {
                platform: true,
                ..Default::default()
            }
        } else {
            Modifiers {
                control: true,
                ..Default::default()
            }
        }
    }

    #[test]
    fn the_page_list_selects_by_toggle_and_range() {
        let mut selection = Selection::default();
        selection.click(2, platform());
        selection.click(4, platform());
        assert_eq!(selection.pages, BTreeSet::from([2, 4]));
        selection.click(2, platform());
        assert_eq!(selection.pages, BTreeSet::from([4]));
        selection.click(
            7,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        assert_eq!(selection.pages, (2..=7).collect());
        selection.click(5, Modifiers::default());
        assert!(selection.pages.is_empty());
    }
}
