//! Optimize PDF (A14, M18 piece 3b), after `PdfOptimizeDialog.vue`: a preset, Optimize, then the copy's
//! size against the file's with Save Copy…, which writes it to a new file and opens it in this tab, the
//! source unchanged. Unsaved edits are saved first (`saveIfDirty`). A PDF/A document asks to remove its
//! conformance from the copy; a signed, encrypted or XFA one says why it cannot be optimized. D28: no
//! custom settings, contents analysis or preview comparison; the five presets as BASE defines them.
use super::{Dialog, Panel, Viewer, sheet::Sheet};
use crate::{
    engine::Error,
    jobs::{self, Stop},
    pilot_edit::optimize::{self, Candidate, Optimized, PRESETS},
    shell::settings::Settings,
};
use gpui::{App, Context, KeyDownEvent, Window};
use serde_json::json;
use std::path::PathBuf;

enum State {
    Choosing,
    /// The edits are being saved; the run starts when the Save publishes.
    Saving,
    Running(Stop),
    Ready(Box<Candidate>, u64),
    /// Title and message keys, with any detail line.
    Notice(&'static str, String),
}

pub(in crate::viewport) struct OptimizeDialog {
    preset: usize,
    /// The PDF/A level of a refusal, and whether the reader accepted removing it.
    pdfa: Option<(String, bool)>,
    state: State,
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

impl OptimizeDialog {
    pub(in crate::viewport) fn new() -> Self {
        Self {
            // `balancedScanned` is BASE's default preset.
            preset: 2,
            pdfa: None,
            state: State::Choosing,
        }
    }
}

impl OptimizeDialog {
    pub(super) fn stop(&self) {
        if let State::Running(stop) = &self.state {
            stop.stop();
        }
    }
}

impl Viewer {
    fn optimize_dialog(&mut self) -> Option<(&mut usize, &mut OptimizeDialog)> {
        match &mut self.controls.dialog {
            Some(Dialog {
                panel: Panel::Optimize(dialog),
                selected,
                ..
            }) => Some((selected, dialog)),
            _ => None,
        }
    }

    fn optimize_rows_of(dialog: &OptimizeDialog) -> usize {
        match dialog.state {
            State::Choosing | State::Saving | State::Running(_) => {
                PRESETS.len() + usize::from(dialog.pdfa.is_some()) + 1
            }
            State::Ready(..) => 3,
            State::Notice(..) => 2,
        }
    }

    /// The rows for the diagnostic log.
    pub(super) fn optimize_rows(&self) -> Vec<String> {
        let Some(Dialog {
            panel: Panel::Optimize(dialog),
            ..
        }) = &self.controls.dialog
        else {
            return Vec::new();
        };
        let state = match &dialog.state {
            State::Choosing => "choosing".to_owned(),
            State::Saving => "saving".into(),
            State::Running(_) => "running".into(),
            State::Ready(candidate, _) => {
                format!("ready:{}:{}", candidate.original, candidate.optimized)
            }
            State::Notice(title, _) => format!("notice:{title}"),
        };
        let mut rows = vec![
            format!("state:{state}"),
            format!("preset:{}", PRESETS[dialog.preset].0),
        ];
        if let Some((level, accepted)) = &dialog.pdfa {
            rows.push(format!("pdfa:{level}:{accepted}"));
        }
        rows
    }

    pub(super) fn optimize_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((selected, dialog)) = self.optimize_dialog() else {
            return;
        };
        *selected = index;
        match &dialog.state {
            State::Choosing => {
                let pdfa_row = dialog.pdfa.is_some().then_some(PRESETS.len());
                if index < PRESETS.len() {
                    dialog.preset = index;
                } else if Some(index) == pdfa_row {
                    if let Some((_, accepted)) = &mut dialog.pdfa {
                        *accepted = !*accepted;
                    }
                } else {
                    self.optimize_start(cx);
                }
            }
            State::Ready(..) => match index {
                0 => self.optimize_save_copy(cx),
                1 => {
                    dialog.state = State::Choosing;
                    *selected = 0;
                }
                _ => self.dismiss(window, cx),
            },
            State::Notice(..) => match index {
                0 => {
                    dialog.state = State::Choosing;
                    *selected = 0;
                }
                _ => self.dismiss(window, cx),
            },
            State::Saving | State::Running(_) => {}
        }
        cx.notify();
    }

    pub(super) fn optimize_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let Some((selected, dialog)) = self.optimize_dialog() else {
            return false;
        };
        let row = *selected;
        let rows = Self::optimize_rows_of(dialog);
        match key {
            "escape" => match &dialog.state {
                State::Running(stop) => stop.stop(),
                State::Saving => {}
                _ => self.dismiss(window, cx),
            },
            "tab" | "down" | "up" => {
                let back = key == "up" || (key == "tab" && m.shift);
                *selected = if back {
                    (row + rows - 1) % rows
                } else {
                    (row + 1) % rows
                };
            }
            "enter" | "space" if !event.is_held => self.optimize_row(row, window, cx),
            _ => {}
        }
        cx.notify();
        true
    }

    /// Optimize: unsaved edits are saved first, then the run starts on the saved bytes.
    fn optimize_start(&mut self, cx: &mut Context<Self>) {
        let dirty = self.shared().is_some_and(|shared| shared.read(cx).dirty());
        if dirty {
            if let Some((_, dialog)) = self.optimize_dialog() {
                dialog.state = State::Saving;
            }
            self.record(json!({"event": "optimize-saving"}));
            self.save(cx);
            return;
        }
        self.optimize_run(cx);
    }

    /// The Save Optimize asked for has ended: the run starts when it published.
    pub(in crate::viewport) fn optimize_saved(&mut self, published: bool, cx: &mut Context<Self>) {
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        if !matches!(dialog.state, State::Saving) {
            return;
        }
        if published {
            self.optimize_run(cx);
        } else {
            dialog.state = State::Notice(
                "optimizePdf.notice.failedTitle",
                text(cx, "optimizePdf.notice.failed"),
            );
        }
        cx.notify();
    }

    fn optimize_run(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (input, generation, protected) = {
            let shared = shared.read(cx);
            (shared.view_path(), shared.generation, shared.protected)
        };
        // A protected PDF opened decrypted is never rewritten by Optimize (`OPTIMIZE_ENCRYPTED_REFUSAL_ERROR`).
        if protected {
            self.optimize_ran(Ok(Optimized::Ineligible("encrypted")), generation, cx);
            return;
        }
        let owner = shared.read(cx).key;
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        let preset = PRESETS[dialog.preset].0;
        let remove_pdfa = dialog.pdfa.as_ref().is_some_and(|(_, accepted)| *accepted);
        let stop = Stop::default();
        dialog.state = State::Running(stop.clone());
        self.record(
            json!({"event": "optimize-started", "preset": preset, "removePdfa": remove_pdfa}),
        );
        let task = cx.background_executor().spawn(async move {
            let supervisor = jobs::app().map_err(|error| Some(Error::from(error)))?;
            optimize::optimize(
                &supervisor,
                owner,
                &input,
                preset,
                remove_pdfa,
                &stop,
                &mut |_, _| {},
            )
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |viewer, cx| viewer.optimize_ran(result, generation, cx));
        })
        .detach();
    }

    fn optimize_ran(
        &mut self,
        result: Result<Optimized, Option<Error>>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let strings = cx.global::<Settings>().active.strings.clone();
        let Some((selected, dialog)) = self.optimize_dialog() else {
            return;
        };
        *selected = 0;
        let (state, event) = match result {
            Ok(Optimized::Ready(candidate)) => {
                let event = json!({"event": "optimize-ready", "original": candidate.original,
                    "optimized": candidate.optimized, "pages": candidate.pages});
                (State::Ready(Box::new(candidate), generation), event)
            }
            Ok(Optimized::NotSmaller {
                original,
                optimized,
            }) => (
                State::Notice(
                    "optimizePdf.notice.notSmallerTitle",
                    strings
                        .text("optimizePdf.notice.notSmallerSizes")
                        .replace("{optimized}", &optimize::size(optimized))
                        .replace("{original}", &optimize::size(original)),
                ),
                json!({"event": "optimize-not-smaller", "original": original, "optimized": optimized}),
            ),
            Ok(Optimized::Invalid) => (
                State::Notice(
                    "optimizePdf.notice.invalidTitle",
                    strings.text("optimizePdf.notice.invalid").into(),
                ),
                json!({"event": "optimize-invalid"}),
            ),
            Ok(Optimized::Ineligible(reason)) => {
                let key = match reason {
                    "signed" => "optimizePdf.ineligible.signed",
                    "encrypted" => "optimizePdf.ineligible.encrypted",
                    _ => "optimizePdf.ineligible.xfa",
                };
                (
                    State::Notice("optimizePdf.ineligible.title", strings.text(key).into()),
                    json!({"event": "optimize-ineligible", "reason": reason}),
                )
            }
            Ok(Optimized::Pdfa(level)) => {
                dialog.pdfa = Some((level.clone(), false));
                (
                    State::Choosing,
                    json!({"event": "optimize-pdfa", "level": level}),
                )
            }
            Err(None) => (State::Choosing, json!({"event": "optimize-cancelled"})),
            Err(Some(error)) => (
                State::Notice(
                    "optimizePdf.notice.failedTitle",
                    strings.text("optimizePdf.notice.failed").into(),
                ),
                json!({"event": "optimize-failed", "code": error.code}),
            ),
        };
        dialog.state = state;
        self.record(event);
        cx.notify();
    }

    /// Save Copy…: a new file the reader names, then this tab opens it.
    fn optimize_save_copy(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (source, generation, dirty) = {
            let shared = shared.read(cx);
            (shared.destination(), shared.generation, shared.dirty())
        };
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        // The copy belongs to the bytes it was made from (`isOptimizedPdfCandidateCurrent`).
        if !matches!(&dialog.state, State::Ready(_, made) if *made == generation) || dirty {
            dialog.state = State::Notice(
                "optimizePdf.notice.documentChangedTitle",
                text(cx, "optimizePdf.notice.documentChanged"),
            );
            self.record(json!({"event": "optimize-stale"}));
            return;
        }
        let directory = source
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let name = optimize::copy_name(&source);
        let response = cx.prompt_for_new_path(&directory, Some(&name));
        self.controls.set_picker(true);
        cx.spawn(async move |this, cx| {
            let chosen = response.await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.controls.set_picker(false);
                match chosen {
                    Ok(Ok(Some(path))) => viewer.optimize_write(path, source, cx),
                    _ => viewer.record(json!({"event": "optimize-save-cancelled"})),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn optimize_write(&mut self, destination: PathBuf, source: PathBuf, cx: &mut Context<Self>) {
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        let State::Ready(candidate, _) = std::mem::replace(&mut dialog.state, State::Choosing)
        else {
            return;
        };
        let target = destination.clone();
        let task = cx.background_executor().spawn(async move {
            // The candidate's scratch lives until the copy is written.
            optimize::save_copy(&candidate.output.path, &target, &source).map(|()| *candidate)
        });
        cx.spawn(async move |this, cx| {
            let written = task.await;
            let _ = this.update(cx, |viewer, cx| match written {
                Ok(candidate) => {
                    viewer.record(
                        json!({"event": "optimize-saved", "original": candidate.original,
                        "optimized": candidate.optimized,
                        "name": destination.file_name().unwrap_or_default().to_string_lossy()}),
                    );
                    viewer.controls.dialog = None;
                    // The tab continues with the smaller file; the source stays as it was.
                    viewer.open(destination, cx);
                }
                Err(error) => {
                    viewer.record(json!({"event": "optimize-save-failed", "code": error.code}));
                    if let Some((_, dialog)) = viewer.optimize_dialog() {
                        dialog.state =
                            State::Notice("optimizePdf.notice.failedTitle", error.message);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn optimize_sheet(&self, dialog: &OptimizeDialog, cx: &App) -> Sheet {
        let strings = &cx.global::<Settings>().active.strings;
        let dirty = self.shared().is_some_and(|shared| shared.read(cx).dirty());
        let mut description = format!(
            "{} {}",
            text(cx, "optimizePdf.dialogDescription"),
            text(cx, "optimizePdf.guarantee")
        );
        let (rows, status) = match &dialog.state {
            State::Choosing | State::Saving | State::Running(_) => {
                let mut rows: Vec<(String, String)> = PRESETS
                    .iter()
                    .enumerate()
                    .map(|(index, (_, label))| {
                        (
                            strings.text(label).to_owned(),
                            if index == dialog.preset { "●" } else { "○" }.into(),
                        )
                    })
                    .collect();
                if let Some((level, accepted)) = &dialog.pdfa {
                    description =
                        text(cx, "optimizePdf.pdfa.description").replace("{level}", level);
                    rows.push((
                        text(cx, "optimizePdf.pdfa.acceptLabel"),
                        if *accepted { "✓" } else { "—" }.into(),
                    ));
                }
                let action = match dialog.state {
                    State::Running(_) | State::Saving => {
                        text(cx, "optimizePdf.progress.optimizing")
                    }
                    _ => text(cx, "optimizePdf.optimizeAction"),
                };
                rows.push((action, String::new()));
                let status = match (&dialog.state, &dialog.pdfa) {
                    (State::Running(_), _) => {
                        Some((text(cx, "optimizePdf.progress.optimizing"), false))
                    }
                    (_, Some((level, _))) => Some((
                        text(cx, "optimizePdf.pdfa.title").replace("{level}", level),
                        true,
                    )),
                    _ if dirty => Some((text(cx, "optimizePdf.dirtyNote"), false)),
                    _ => None,
                };
                (rows, status)
            }
            State::Ready(candidate, _) => {
                let sizes = text(cx, "optimizePdf.ready.sizes")
                    .replace("{original}", &optimize::size(candidate.original))
                    .replace("{optimized}", &optimize::size(candidate.optimized));
                let reduction = text(cx, "optimizePdf.ready.reduction").replace(
                    "{percent}",
                    &optimize::reduction(candidate.original, candidate.optimized),
                );
                (
                    vec![
                        (text(cx, "optimizePdf.saveCopyAction"), String::new()),
                        (text(cx, "optimizePdf.adjustAction"), String::new()),
                        (text(cx, "common.cancel"), "Esc".into()),
                    ],
                    Some((
                        format!(
                            "{} · {sizes} ({reduction}), {}. {}",
                            text(cx, "optimizePdf.ready.title"),
                            strings.count(
                                "optimizePdf.ready.pagesOptimized",
                                candidate.optimized_pages as usize
                            ),
                            text(cx, "optimizePdf.ready.switchNote")
                        ),
                        false,
                    )),
                )
            }
            State::Notice(title, message) => (
                vec![
                    (text(cx, "optimizePdf.adjustAction"), String::new()),
                    (text(cx, "common.close"), "Esc".into()),
                ],
                Some((format!("{}: {message}", strings.text(title)), true)),
            ),
        };
        Sheet {
            title: text(cx, "optimizePdf.title"),
            description,
            rows,
            status,
        }
    }
}
