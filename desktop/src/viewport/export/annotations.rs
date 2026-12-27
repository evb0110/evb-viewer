//! Takes the annotations of the list out of the document: copied, or saved as a text or Word file.
//!
//! Each one gives the words it marks, its note, its replies, and its page. They stand in page order
//! and, on one page, from the top down and along the line.
use super::*;
use crate::{
    jobs::files,
    output::annotations::{Form, Target},
    pilot_edit::geometry::Rect,
    shell::catalog::Strings,
    viewport::marked_words::{FilterGaps, Passage},
};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::viewport) enum TakeOut {
    Copy,
    Text,
    Word,
}

impl TakeOut {
    pub(in crate::viewport) fn name(self) -> &'static str {
        match self {
            Self::Copy => "copy-annotations",
            Self::Text => "save-annotations-as-text",
            Self::Word => "save-annotations-as-word",
        }
    }

    fn form(self) -> Option<Form> {
        match self {
            Self::Copy => None,
            Self::Text => Some(Form::Text),
            Self::Word => Some(Form::Word),
        }
    }
}

/// One annotation, without the words under it.
#[derive(Clone, Debug, Default)]
pub(in crate::viewport) struct TakenOut {
    pub id: String,
    /// From 1.
    pub page: u32,
    /// The page label printed in the document.
    pub printed: Option<String>,
    /// Where it starts on the page.
    pub start: Option<Rect>,
    pub marks_text: bool,
    pub note: String,
    pub replies: Vec<(String, String)>,
}

/// The words under each text mark by annotation ID. `None`: the page could not be read.
type Marked = HashMap<String, Option<Passage>>;

fn place_in_order(list: &mut [TakenOut], words: &Marked) {
    let edge = |item: &TakenOut| {
        item.start
            .map_or((0., 0., 0.), |r| (r.top, r.left, r.height))
    };
    list.sort_by(|a, b| {
        let by_page = a.page.cmp(&b.page);
        by_page.then(edge(a).0.total_cmp(&edge(b).0))
    });
    let mut from = 0;
    while from < list.len() {
        let (top, _, height) = edge(&list[from]);
        // A tall drawing is not a line of text.
        let reach = top + height.min(0.03) / 2.;
        let page = list[from].page;
        let line = list[from..]
            .iter()
            .take_while(|item| item.page == page && edge(item).0 <= reach)
            .count();
        let line = &mut list[from..from + line];
        let rtl = line.iter().any(|item| {
            // A sticky note marks no words, and neither does a mark on a scan.
            let words = words.get(&item.id).and_then(Option::as_ref);
            let text = words.map(|words| words.text.as_str());
            let text = text.filter(|text| !text.is_empty());
            crate::ocr::review::paragraph_rtl(text.unwrap_or(&item.note), false)
        });
        line.sort_by(|a, b| {
            let order = edge(a).1.total_cmp(&edge(b).1);
            if rtl { order.reverse() } else { order }
        });
        from += line.len();
    }
}

fn page_line(item: &TakenOut, strings: &Strings) -> String {
    let page = item.page.to_string();
    match &item.printed {
        Some(printed) if *printed != page => fill(
            strings.text("annotations.onPrintedPage"),
            &[("printed", printed.clone()), ("page", page)],
        ),
        _ => fill(strings.text("annotations.onPage"), &[("page", page)]),
    }
}

/// The list as text, an empty line between two annotations.
fn compose(
    list: &mut [TakenOut],
    words: &Marked,
    strings: &Strings,
    notice: Option<String>,
) -> String {
    place_in_order(list, words);
    let mut blocks = Vec::with_capacity(list.len());
    blocks.extend(notice);
    for item in list.iter() {
        let mut lines = Vec::new();
        if item.marks_text {
            lines.push(match words.get(&item.id) {
                Some(Some(words)) if !words.text.is_empty() => format!("\"{}\"", words.text),
                Some(Some(words)) if words.complete => {
                    strings.text("annotations.noMarkedText").to_owned()
                }
                _ => strings.text("annotations.unreadMarkedText").to_owned(),
            });
        }
        if !item.note.is_empty() {
            lines.push(item.note.clone());
        }
        for (author, text) in &item.replies {
            lines.push(if author.is_empty() {
                text.clone()
            } else {
                format!("{author}: {text}")
            });
        }
        lines.push(page_line(item, strings));
        // A PDF writes line ends in a note as CR.
        blocks.push(lines.join("\n").replace("\r\n", "\n").replace('\r', "\n"));
    }
    blocks.join("\n\n")
}

fn partial(words: &Marked) -> bool {
    words.values().flatten().any(|words| !words.complete)
}

/// What the job did.
struct Done {
    text: String,
    count: usize,
    gaps: FilterGaps,
}

fn file_name(document: &Path, form: Form, strings: &Strings) -> String {
    let extension = form.extension();
    let stem = document.file_stem().map(|stem| stem.to_string_lossy());
    let title = strings.text("annotations.annotations");
    stem.filter(|stem| !stem.is_empty())
        .and_then(|stem| {
            let name = format!("{stem}{extension}");
            crate::store::publication::name_with_suffix(&name, &format!(" - {title}")).ok()
        })
        .unwrap_or_else(|| format!("{title}{extension}"))
}

impl Viewer {
    pub(in crate::viewport) fn take_out_annotations(
        &mut self,
        how: TakeOut,
        cx: &mut Context<Self>,
    ) {
        if self.reopening() {
            self.editor.feedback_key(FilterGaps::CHANGED);
            cx.notify();
            return;
        }
        if self.exporting() {
            return;
        }
        let filtered = self.annotations_filter_active(cx);
        let Some(mut filter_gaps) = self.filter_gaps(filtered) else {
            self.editor.feedback_key("common.loading");
            cx.notify();
            return;
        };
        let mut list = self.annotations_to_take_out(cx);
        if list.is_empty() {
            cx.notify();
            return;
        }
        let mut words = self.words_of(&list.iter().map(|item| item.id.as_str()).collect());
        let (Some(document), Some(shared)) = (self.document.as_ref(), self.shared()) else {
            return;
        };
        let (grant, revision) = (document.grant.clone(), document.revision.to_string());
        let owner = shared.read(cx).key;
        let source_id = document.id;
        let strings = cx.global::<Settings>().active.strings.clone();
        let mut notices = Vec::new();
        if let Some(read) = shared.read(cx).inventory().filter(|read| !read.complete) {
            if read.unreadable_pages.is_empty() {
                notices.push(
                    strings
                        .text("annotations.inventoryIncompleteTitle")
                        .to_owned(),
                );
            } else {
                notices.push(crate::viewport::comments::unreadable_pages_detail(
                    &read.unreadable_pages,
                    &strings,
                    false,
                ));
            }
        }
        notices.extend(filter_gaps.notes(&strings));
        let notice = (!notices.is_empty()).then(|| notices.join("\n"));
        let pages = words.pages_to_read();
        let mut target = None;
        if let Some(form) = how.form() {
            let Some(source) = self.text_source(cx) else {
                self.open_error("errors.export.writeFailed", None, cx);
                return;
            };
            let directory = crate::output::folder(&source.destination);
            let name = file_name(&source.destination, form, &strings);
            let choice = cx.prompt_for_new_path(&directory, Some(&name));
            self.controls.set_picker(true);
            target = Some((source, form, choice));
        }
        self.export.outcome = None;
        cx.notify();
        let format = strings.clone();
        let compose_list = move |words: crate::viewport::marked_words::AllWords| {
            filter_gaps.partial |= partial(&words.found);
            filter_gaps.file_changed |= words.file_changed;
            filter_gaps.unread = filter_gaps
                .unread
                .max(words.found.values().filter(|w| w.is_none()).count());
            Done {
                text: compose(&mut list, &words.found, &format, notice),
                count: list.len(),
                gaps: filter_gaps,
            }
        };
        if target.is_none() && pages == 0 {
            self.annotations_taken_out(Ok(Some(compose_list(words))), None, cx);
            return;
        }
        self.export._task = Some(cx.spawn(async move |viewer, cx| {
            let target = match target {
                None => None,
                Some((source, form, choice)) => {
                    let choice = choice.await;
                    let closed = SystemTime::now();
                    let target = match choice {
                        Ok(Ok(Some(path))) => {
                            let (place, words) = (path.clone(), strings.clone());
                            // The drive can take its time to tell what is there.
                            let work = move || {
                                let target = Target::choose(source, form, &path, &words)?;
                                crate::output::in_time(&path, closed, &words)?;
                                Ok((target, path))
                            };
                            Ok(Some(
                                files::run(place, cx.background_executor(), work).await,
                            ))
                        }
                        Ok(Ok(None)) => Ok(None),
                        _ => Err(()),
                    };
                    let target = viewer.update(cx, |viewer, cx| {
                        viewer.controls.set_picker(false);
                        cx.notify();
                        match target {
                            Ok(Some(Ok(target))) => return Some(target),
                            Ok(None) => {}
                            Ok(Some(Err(notice))) => {
                                if viewer.shared().is_some_and(|doc| doc.read(cx).key == owner) {
                                    viewer.annotations_taken_out(Err(notice), None, cx);
                                }
                            }
                            Err(()) => {
                                viewer.open_error("errors.export.writeFailed", None, cx);
                            }
                        }
                        None
                    });
                    let Ok(Some(target)) = target else {
                        return;
                    };
                    #[cfg(test)]
                    crate::store::drill::point("annotations:chosen").unwrap();
                    Some(target)
                }
            };
            let stop = Stop::default();
            let current = move |v: &Viewer, cx: &gpui::App| {
                v.document.as_ref().is_some_and(|doc| doc.id == source_id)
                    && v.shared().is_some_and(|doc| doc.read(cx).key == owner)
            };
            let changed = || {
                let line = strings.text(FilterGaps::CHANGED);
                output::OutputNotice::diagnostic(line.to_owned(), "document changed")
            };
            let started = viewer.update(cx, |viewer, cx| {
                if !current(viewer, cx) {
                    viewer.annotations_taken_out(Err(changed()), None, cx);
                    return false;
                }
                viewer.export.running = Some((Running::Annotations(stop.clone()), 0, pages));
                cx.notify();
                true
            });
            if !matches!(started, Ok(true)) {
                return;
            }
            let (target, saved) = target.unzip();
            let (tx, rx) = futures::channel::mpsc::unbounded();
            let executor = cx.background_executor().clone();
            let work = async {
                let mut memory = words.resident_only();
                let offset = memory.pages_to_read();
                if offset > 0 {
                    let (source, rev, cpu, progress) =
                        (grant.clone(), revision.clone(), stop.clone(), tx.clone());
                    words = executor
                        .spawn(async move {
                            memory.read(source, rev, &cpu, &|n| {
                                let _ = progress.unbounded_send((n, pages));
                            });
                            words.found.extend(memory.found);
                            words
                        })
                        .await;
                }
                if offset < pages && !stop.stopped() {
                    let read = stop.clone();
                    let Some(done) = stop
                        .file(files::run(grant.path.clone(), &executor, move || {
                            words.read(grant, revision, &read, &|n| {
                                let _ = tx.unbounded_send((offset + n, pages));
                            });
                            words
                        }))
                        .await
                    else {
                        return Ok(None);
                    };
                    words = done;
                }
                if stop.stopped() {
                    return Ok(None);
                }
                let done = executor.spawn(async move { compose_list(words) }).await;
                if let Some((target, path)) = target.zip(saved.clone()) {
                    let (write, labels) = (stop.clone(), strings.clone());
                    let save = move || {
                        target
                            .save(&done.text, &write, &labels)
                            .map(|ok| ok.then_some(done))
                    };
                    return stop
                        .file(files::run(path, &executor, save))
                        .await
                        .unwrap_or(Ok(None));
                }
                Ok::<_, output::OutputNotice>((!stop.stopped()).then_some(done))
            };
            let progress = report_progress(viewer.clone(), cx.clone(), rx);
            let (result, ()) = futures::join!(work, progress);
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.export.running = None;
                cx.notify();
                let result = if saved.is_none() && !current(viewer, cx) {
                    Err(changed())
                } else {
                    result
                };
                viewer.annotations_taken_out(result, saved, cx);
            });
        }));
    }

    /// Puts the text on the clipboard unless it went to the file `saved`, and says what was done.
    fn annotations_taken_out(
        &mut self,
        result: Result<Option<Done>, output::OutputNotice>,
        saved: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let strings = cx.global::<Settings>().active.strings.clone();
        let mut outcome = ExportOutcome {
            seq: next_export_outcome_seq(),
            line: String::new(),
            description: None,
            detail: None,
            warn: false,
            retry: None,
            reveal: None,
        };
        let event = match result {
            Ok(Some(done)) => {
                let name = saved.as_ref().and_then(|path| path.file_name());
                let mut notes: Vec<String> = name
                    .iter()
                    .map(|name| name.to_string_lossy().into())
                    .collect();
                let gaps = done.gaps.notes(&strings);
                outcome.warn = !gaps.is_empty();
                notes.extend(gaps);
                outcome.description = (!notes.is_empty()).then(|| notes.join("\n"));
                if saved.is_some() {
                    outcome.line = strings.text("annotations.saved").to_owned();
                    outcome.reveal = saved;
                    "saved"
                } else {
                    outcome.line = strings.count("annotations.copied", done.count);
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(done.text));
                    "copied"
                }
            }
            Ok(None) => {
                outcome.line = format!(
                    "{} · {}",
                    strings.text("annotations.annotations"),
                    strings.text("annotations.replyStatus.cancelled")
                );
                "cancelled"
            }
            Err(notice) => {
                crate::app_log::error(&format!(
                    "saving annotations failed: {}",
                    notice.diagnostic_text()
                ));
                outcome.line = notice.line;
                outcome.detail = notice.detail;
                outcome.warn = true;
                "failed"
            }
        };
        self.export.outcome = Some(outcome);
        self.record(serde_json::json!({"event": "annotations-taken-out", "outcome": event}));
        cx.notify();
    }
}

#[cfg(test)]
#[path = "annotations_tests.rs"]
mod tests;
