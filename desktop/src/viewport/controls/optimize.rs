//! Optimize PDF (A14, M18 pieces 3b and 3c), after `PdfOptimizeDialog.vue` and
//! `useDocumentWorkspaceOptimizeDialog.ts`. Opening it inspects the document: the summary line (size,
//! pages, image share, resolution, image kinds, scanned pages), the preset it recommends, which starts
//! selected, and whether Optimize may rewrite it at all. The reader picks a preset or customizes BASE's
//! settings (compression, resolution, scale, colour, quality, scope and the advanced switches), then
//! Optimize runs with progress and Cancel. Unsaved edits are saved first (`saveIfDirty`). A ready copy
//! shows its sizes; Compare presets runs another preset and tags each with its reduction; Inspect sample
//! page shows a page of the source and of the copy side by side; Save Copy… writes it to a new file that
//! this tab then shows, the source unchanged. A run that made no copy says why, with BASE's suggestion.
//! D28: the same choices as rows, keys and status lines instead of BASE's controls; no live JPEG draft
//! before the run, as the comparison of the real copy shows the same outcome.
use super::{Dialog, Panel, Viewer};
use crate::{
    engine::Error,
    jobs::{self, Stop},
    pilot_edit::optimize::{
        self, COLORS, Candidate, Choice, DPI_BOUNDS, DPI_CHOICES, Inspection, Optimized, PRESETS,
        QUALITY_BOUNDS, SCALE_CHOICES, Settings as Values,
    },
    shell::{settings::Settings, theme::Theme},
    ui::dialog::ButtonKind,
};
use gpui::{
    AnyElement, App, ClickEvent, Context, KeyDownEvent, MouseButton, MouseDownEvent, RenderImage,
    Role, SharedString, Window, div, img, prelude::*, px,
};
use serde_json::json;
use std::{path::PathBuf, sync::Arc};

enum State {
    Choosing,
    /// The edits are being saved; the run starts when the Save publishes.
    Saving,
    Running(Stop, u32, u32),
    Ready(Box<Candidate>, u64),
    /// Why a run made no copy: title and message, with what to try instead.
    Notice(&'static str, String, Option<&'static str>),
}

/// A page of the source and of the copy, side by side.
struct Preview {
    pages: Vec<u32>,
    at: usize,
    images: Option<(Arc<RenderImage>, Arc<RenderImage>)>,
}

pub(in crate::viewport) struct OptimizeDialog {
    preset: usize,
    /// The reader's own settings, when Customize settings is on.
    custom: Option<Values>,
    /// The PDF/A level the copy would lose, and whether the reader accepted it.
    pdfa: Option<(String, bool)>,
    /// `None` while the document is being inspected; `Some(None)` when it could not be.
    inspection: Option<Option<Inspection>>,
    state: State,
    /// The reduction each preset reached, from runs of this session (`presetResults`).
    results: [Option<String>; 5],
    preview: Option<Preview>,
}

/// The rows of the custom settings, in order.
const CUSTOM_ROWS: [&str; 9] = [
    "mode",
    "dpi",
    "scale",
    "color",
    "quality",
    "scope",
    "flate",
    "lossless-images",
    "thumbnails",
];

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

fn image_of(rgba: image::RgbaImage) -> Arc<RenderImage> {
    let mut rgba = rgba;
    super::super::rgba_to_bgra(&mut rgba);
    Arc::new(RenderImage::new([image::Frame::new(rgba)]))
}

impl OptimizeDialog {
    pub(in crate::viewport) fn new() -> Self {
        Self {
            // `balancedScanned` until the inspection recommends one.
            preset: 2,
            custom: None,
            pdfa: None,
            inspection: None,
            state: State::Choosing,
            results: Default::default(),
            preview: None,
        }
    }

    pub(super) fn stop(&self) {
        if let State::Running(stop, ..) = &self.state {
            stop.stop();
        }
    }

    fn choice(&self) -> Choice {
        match &self.custom {
            Some(values) => Choice::Custom(values.clone()),
            None => Choice::Preset(self.preset),
        }
    }

    fn ineligible(&self) -> Option<&'static str> {
        self.inspection.as_ref()?.as_ref()?.ineligible
    }

    /// The row ids, in order: what the keyboard walks and the diagnostic log lists.
    fn rows(&self) -> Vec<String> {
        if self.ineligible().is_some() {
            return vec!["close".into()];
        }
        match &self.state {
            State::Choosing | State::Saving => {
                let mut rows: Vec<String> = PRESETS
                    .iter()
                    .map(|(id, _)| format!("preset:{id}"))
                    .collect();
                rows.push(format!("customize:{}", self.custom.is_some()));
                if let Some(values) = &self.custom {
                    rows.extend(
                        CUSTOM_ROWS
                            .iter()
                            .map(|row| format!("{row}:{}", value_id(row, values))),
                    );
                }
                if let Some((level, accepted)) = &self.pdfa {
                    rows.push(format!("pdfa:{level}:{accepted}"));
                }
                rows.push("optimize".into());
                rows
            }
            State::Running(..) => vec!["cancel-run".into()],
            State::Ready(candidate, _) => {
                let mut rows = vec!["save-copy".to_owned()];
                rows.extend(PRESETS.iter().enumerate().map(|(index, (id, _))| {
                    format!(
                        "compare:{id}:{}",
                        self.results[index].clone().unwrap_or_default()
                    )
                }));
                rows.push(format!("inspect:{}", self.preview.is_some()));
                if candidate.minimal_savings()
                    && let Some(next) = optimize::stronger(self.preset, self.inspected())
                {
                    rows.push(format!("try:{}", PRESETS[next].0));
                }
                rows.push("adjust".into());
                rows.push("cancel".into());
                rows
            }
            State::Notice(_, _, suggestion) => {
                let mut rows = Vec::new();
                if let Some(suggestion) = suggestion {
                    rows.push(format!("suggest:{suggestion}"));
                }
                rows.push("adjust".into());
                rows.push("close".into());
                rows
            }
        }
    }

    fn inspected(&self) -> Option<&Inspection> {
        self.inspection.as_ref()?.as_ref()
    }
}

/// The log's value of a custom row.
fn value_id(row: &str, values: &Values) -> String {
    match row {
        "mode" => if values.lossy { "lossy" } else { "lossless" }.into(),
        "dpi" => values
            .max_dpi
            .map_or("original".into(), |dpi| dpi.to_string()),
        "scale" => format!("{}", (values.image_scale * 100.).round()),
        "color" => COLORS[values.color].into(),
        "quality" => values.jpeg_quality.to_string(),
        "scope" => if values.all {
            "all"
        } else {
            "embeddedImagesOnly"
        }
        .into(),
        "flate" => values.recompress_flate.to_string(),
        "lossless-images" => values.lossless_images.to_string(),
        _ => values.strip_thumbnails.to_string(),
    }
}

/// Steps a custom setting by `delta` (Left and Right; Enter and Space step forward).
fn step(row: &str, values: &mut Values, delta: i32, coarse: bool) {
    let cycle = |at: usize, len: usize| ((at as i32 + delta).rem_euclid(len as i32)) as usize;
    match row {
        "mode" => values.lossy = !values.lossy,
        "dpi" if coarse => {
            // Shift: a resolution of the reader's own, ten DPI at a time.
            let current = values.max_dpi.unwrap_or(300) as i32;
            values.max_dpi =
                Some((current + 10 * delta).clamp(DPI_BOUNDS.0 as i32, DPI_BOUNDS.1 as i32) as u32);
        }
        "dpi" => {
            let choices: Vec<Option<u32>> = std::iter::once(None)
                .chain(DPI_CHOICES.iter().copied().map(Some))
                .collect();
            let at = choices
                .iter()
                .position(|choice| *choice == values.max_dpi)
                .unwrap_or(1);
            values.max_dpi = choices[cycle(at, choices.len())];
        }
        "scale" => {
            let at = SCALE_CHOICES
                .iter()
                .position(|scale| (scale - values.image_scale).abs() < 0.005)
                .unwrap_or(0);
            values.image_scale = SCALE_CHOICES[cycle(at, SCALE_CHOICES.len())];
        }
        "color" => values.color = cycle(values.color, COLORS.len()),
        "quality" => {
            let by = if coarse { 10 } else { 1 };
            values.jpeg_quality = (i32::from(values.jpeg_quality) + by * delta)
                .clamp(i32::from(QUALITY_BOUNDS.0), i32::from(QUALITY_BOUNDS.1))
                as u8;
        }
        "scope" => values.all = !values.all,
        "flate" => values.recompress_flate = !values.recompress_flate,
        "lossless-images" => values.lossless_images = !values.lossless_images,
        _ => values.strip_thumbnails = !values.strip_thumbnails,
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

    /// The rows for the diagnostic log.
    pub(super) fn optimize_rows(&self) -> Vec<String> {
        match &self.controls.dialog {
            Some(Dialog {
                panel: Panel::Optimize(dialog),
                ..
            }) => dialog.rows(),
            _ => Vec::new(),
        }
    }

    /// Opening the dialog inspects the document on a worker.
    pub(super) fn optimize_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_panel(Panel::Optimize(Box::new(OptimizeDialog::new())), window, cx);
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (path, protected) = {
            let shared = shared.read(cx);
            (shared.view_path(), shared.protected)
        };
        let task = cx
            .background_executor()
            .spawn(async move { optimize::inspect(&path) });
        cx.spawn(async move |this, cx| {
            let inspected = task.await;
            let _ = this.update(cx, |viewer, cx| {
                let event = match &inspected {
                    Ok(found) => json!({"event": "optimize-inspected", "pages": found.page_count,
                        "recommended": found.recommended.map(|index| PRESETS[index].0),
                        "ineligible": found.ineligible.or(protected.then_some("encrypted")),
                        "pdfa": found.pdfa, "images": found.image_count}),
                    Err(error) => json!({"event": "optimize-inspected", "error": error.code}),
                };
                viewer.record(event);
                let Some((selected, dialog)) = viewer.optimize_dialog() else {
                    return;
                };
                let mut found = inspected.ok();
                if let Some(found) = &mut found {
                    // A protected PDF opened decrypted is never rewritten (`OPTIMIZE_ENCRYPTED_REFUSAL_ERROR`).
                    if protected {
                        found.ineligible = Some("encrypted");
                    }
                    if let Some(level) = &found.pdfa {
                        dialog.pdfa = Some((level.clone(), false));
                    }
                    if let Some(index) = found.recommended {
                        dialog.preset = index;
                        *selected = index;
                    }
                }
                dialog.inspection = Some(found);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn optimize_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.optimize_step(index, 1, false, window, cx);
    }

    fn optimize_step(
        &mut self,
        index: usize,
        delta: i32,
        coarse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((selected, dialog)) = self.optimize_dialog() else {
            return;
        };
        *selected = index;
        let rows = dialog.rows();
        let Some(row) = rows.get(index).cloned() else {
            return;
        };
        let (kind, rest) = row.split_once(':').unwrap_or((row.as_str(), ""));
        match kind {
            "preset" => {
                dialog.preset = index;
                dialog.custom = None;
            }
            "customize" => {
                dialog.custom = match dialog.custom {
                    Some(_) => None,
                    None => Some(Values::of_preset(dialog.preset)),
                };
            }
            "pdfa" => {
                if let Some((_, accepted)) = &mut dialog.pdfa {
                    *accepted = !*accepted;
                }
            }
            "optimize" => self.optimize_start(cx),
            "cancel-run" => dialog.stop(),
            "save-copy" => self.optimize_save_copy(cx),
            "compare" | "try" => {
                let id = rest.split(':').next().unwrap_or_default();
                if let Some(preset) = PRESETS.iter().position(|(preset, _)| *preset == id) {
                    dialog.preset = preset;
                    dialog.custom = None;
                    dialog.preview = None;
                    self.optimize_start(cx);
                }
            }
            "inspect" => {
                // Enter opens or closes the comparison; Left and Right turn its pages (`optimize_turn`).
                match &mut dialog.preview {
                    Some(_) => dialog.preview = None,
                    None => {
                        let sample = dialog.inspected().and_then(|found| found.sample_page);
                        if let State::Ready(candidate, _) = &dialog.state {
                            dialog.preview = Some(Preview {
                                pages: candidate.preview_pages(sample),
                                at: 0,
                                images: None,
                            });
                            self.optimize_preview(cx);
                        }
                    }
                }
            }
            "suggest" => match rest {
                "switchToHighQuality" => {
                    dialog.preset = 1;
                    dialog.custom = None;
                    dialog.state = State::Choosing;
                    self.optimize_start(cx);
                }
                _ => {
                    dialog.custom = Some(dialog.choice().settings());
                    dialog.state = State::Choosing;
                    *selected = PRESETS.len() + 1;
                }
            },
            "adjust" => {
                dialog.state = State::Choosing;
                dialog.preview = None;
                *selected = dialog.preset;
            }
            "cancel" | "close" => self.dismiss(window, cx),
            _ => {
                if let Some(values) = &mut dialog.custom
                    && CUSTOM_ROWS.contains(&kind)
                {
                    step(kind, values, delta, coarse);
                }
            }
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
        let rows = dialog.rows().len();
        match key {
            "escape" => match &dialog.state {
                State::Running(stop, ..) => stop.stop(),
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
            "left" | "right" => {
                let delta = if key == "left" { -1 } else { 1 };
                let kind = dialog.rows().get(row).cloned().unwrap_or_default();
                // Left and Right change a setting or the compared page; elsewhere they do nothing.
                if kind.starts_with("inspect:true") {
                    if let Some(preview) = &mut dialog.preview {
                        let len = preview.pages.len().max(1) as i32;
                        preview.at = ((preview.at as i32 + delta).rem_euclid(len)) as usize;
                    }
                    self.optimize_preview(cx);
                } else if CUSTOM_ROWS
                    .iter()
                    .any(|custom| kind.starts_with(&format!("{custom}:")))
                {
                    self.optimize_step(row, delta, m.shift, window, cx);
                }
            }
            "enter" | "space" if !event.is_held => self.optimize_step(row, 1, false, window, cx),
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
        let failed = text(cx, "optimizePdf.notice.failed");
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        if !matches!(dialog.state, State::Saving) {
            return;
        }
        if published {
            self.optimize_run(cx);
        } else {
            dialog.state = State::Notice("optimizePdf.notice.failedTitle", failed, None);
        }
        cx.notify();
    }

    fn optimize_run(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (input, generation, owner) = {
            let shared = shared.read(cx);
            (shared.view_path(), shared.generation, shared.key)
        };
        let Some((selected, dialog)) = self.optimize_dialog() else {
            return;
        };
        if dialog.ineligible().is_some() {
            return;
        }
        let choice = dialog.choice();
        let remove_pdfa = dialog.pdfa.as_ref().is_some_and(|(_, accepted)| *accepted);
        let stop = Stop::default();
        dialog.state = State::Running(stop.clone(), 0, 0);
        dialog.preview = None;
        *selected = 0;
        let preset = match &choice {
            Choice::Preset(index) => PRESETS[*index].0,
            Choice::Custom(_) => "custom",
        };
        self.record(
            json!({"event": "optimize-started", "preset": preset, "removePdfa": remove_pdfa,
            "settings": choice.settings().overrides()}),
        );
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let run_choice = choice.clone();
        std::thread::spawn(move || {
            let progress = tx.clone();
            let result = jobs::app()
                .map_err(|error| Some(Error::from(error)))
                .and_then(|supervisor| {
                    optimize::optimize(
                        &supervisor,
                        owner,
                        &input,
                        &run_choice,
                        remove_pdfa,
                        &stop,
                        &mut |d, t| {
                            let _ = progress.unbounded_send(Ok((d, t)));
                        },
                    )
                });
            let _ = tx.unbounded_send(Err(Box::new(result)));
        });
        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while let Some(event) = rx.next().await {
                let finished = event.is_err();
                let _ = this.update(cx, |viewer, cx| match event {
                    Ok((done, total)) => {
                        if let Some((_, dialog)) = viewer.optimize_dialog()
                            && let State::Running(_, d, t) = &mut dialog.state
                        {
                            (*d, *t) = (done, total);
                            cx.notify();
                        }
                    }
                    Err(result) => viewer.optimize_ran(*result, choice.clone(), generation, cx),
                });
                if finished {
                    return;
                }
            }
        })
        .detach();
    }

    fn optimize_ran(
        &mut self,
        result: Result<Optimized, Option<Error>>,
        choice: Choice,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let strings = cx.global::<Settings>().active.strings.clone();
        let Some((selected, dialog)) = self.optimize_dialog() else {
            return;
        };
        *selected = 0;
        let notice = |outcome: &Optimized, dialog: &OptimizeDialog| {
            let (key, suggestion) = optimize::declined(outcome, &choice, dialog.inspected());
            let mut message = strings.text(key).to_owned();
            if let Optimized::NotSmaller {
                original,
                optimized,
            } = outcome
            {
                message = message
                    .replace("{optimized}", &strings.format_bytes(*optimized))
                    .replace("{original}", &strings.format_bytes(*original));
            }
            if let Some(dpi) = choice.settings().max_dpi {
                message = message.replace("{dpi}", &dpi.to_string());
            }
            let title = if matches!(outcome, Optimized::Invalid) {
                "optimizePdf.notice.invalidTitle"
            } else {
                "optimizePdf.notice.notSmallerTitle"
            };
            State::Notice(title, message, suggestion)
        };
        let preset = match &choice {
            Choice::Preset(index) => Some(*index),
            Choice::Custom(_) => None,
        };
        let (state, event) = match result {
            Ok(Optimized::Ready(candidate)) => {
                if let Some(index) = preset {
                    dialog.results[index] =
                        Some(optimize::reduction(candidate.original, candidate.optimized));
                }
                let event = json!({"event": "optimize-ready", "original": candidate.original,
                    "optimized": candidate.optimized, "pages": candidate.pages,
                    "minimal": candidate.minimal_savings(), "changed": candidate.changed_pages});
                (State::Ready(Box::new(candidate), generation), event)
            }
            Ok(
                outcome @ Optimized::NotSmaller {
                    original,
                    optimized,
                },
            ) => {
                if let Some(index) = preset {
                    dialog.results[index] = Some("0%".into());
                }
                let state = notice(&outcome, dialog);
                (
                    state,
                    json!({"event": "optimize-not-smaller", "original": original, "optimized": optimized}),
                )
            }
            Ok(outcome @ Optimized::Invalid) => (
                notice(&outcome, dialog),
                json!({"event": "optimize-invalid"}),
            ),
            Ok(Optimized::Ineligible(reason)) => {
                let key = match reason {
                    "signed" => "optimizePdf.ineligible.signed",
                    "encrypted" => "optimizePdf.ineligible.encrypted",
                    _ => "optimizePdf.ineligible.xfa",
                };
                (
                    State::Notice(
                        "optimizePdf.ineligible.title",
                        strings.text(key).into(),
                        None,
                    ),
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
                    None,
                ),
                json!({"event": "optimize-failed", "code": error.code}),
            ),
        };
        dialog.state = state;
        self.record(event);
        cx.notify();
    }

    /// Renders the compared page of the source and of the copy on a worker.
    fn optimize_preview(&mut self, cx: &mut Context<Self>) {
        let source = self.shared().map(|shared| shared.read(cx).view_path());
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        let (Some(source), State::Ready(candidate, _), Some(preview)) =
            (source, &dialog.state, &mut dialog.preview)
        else {
            return;
        };
        let Some(&page) = preview.pages.get(preview.at) else {
            return;
        };
        preview.images = None;
        let copy = candidate.output.path.clone();
        let task = cx
            .background_executor()
            .spawn(async move { optimize::render_pair(&source, &copy, page) });
        cx.spawn(async move |this, cx| {
            let rendered = task.await;
            let _ = this.update(cx, |viewer, cx| {
                let event = match &rendered {
                    Ok((before, after)) => json!({"event": "optimize-preview", "page": page,
                        "width": before.width(), "height": before.height(),
                        "difference": optimize::difference(before, after)}),
                    Err(error) => {
                        json!({"event": "optimize-preview", "page": page, "error": error.code})
                    }
                };
                viewer.record(event);
                if let Some((_, dialog)) = viewer.optimize_dialog()
                    && let Some(preview) = &mut dialog.preview
                    && preview.pages.get(preview.at) == Some(&page)
                    && let Ok((before, after)) = rendered
                {
                    preview.images = Some((image_of(before), image_of(after)));
                }
                cx.notify();
            });
        })
        .detach();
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
        let changed = text(cx, "optimizePdf.notice.documentChanged");
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        // The copy belongs to the bytes it was made from (`isOptimizedPdfCandidateCurrent`).
        if !matches!(&dialog.state, State::Ready(_, made) if *made == generation) || dirty {
            dialog.state = State::Notice("optimizePdf.notice.documentChangedTitle", changed, None);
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
        // PR-X07: re-check the source revision after the destination chooser closes.
        let current = self.shared().map(|shared| {
            let shared = shared.read(cx);
            (shared.destination(), shared.generation, shared.dirty())
        });
        let changed = text(cx, "optimizePdf.notice.documentChanged");
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        let made = match &dialog.state {
            State::Ready(_, made) => Some(*made),
            _ => None,
        };
        let is_current = current.is_some_and(|(current_source, generation, dirty)| {
            candidate_is_current(made, generation, dirty, &current_source, &source)
        });
        if !is_current {
            if matches!(&dialog.state, State::Ready(..)) {
                dialog.state =
                    State::Notice("optimizePdf.notice.documentChangedTitle", changed, None);
                self.record(json!({"event": "optimize-stale"}));
            }
            return;
        }
        let State::Ready(candidate, _) = std::mem::replace(&mut dialog.state, State::Choosing)
        else {
            return;
        };
        dialog.preview = None;
        let made = made.unwrap_or_default();
        let target = destination.clone();
        let task = cx.background_executor().spawn(async move {
            // The candidate's scratch lives until the copy is written.
            let written = optimize::save_copy(&candidate.output.path, &target, &source);
            (written.map(|()| *candidate), source)
        });
        cx.spawn(async move |this, cx| {
            let (written, source) = task.await;
            let _ = this.update(cx, |viewer, cx| match written {
                Ok(candidate) => viewer.optimize_written(
                    (candidate.original, candidate.optimized),
                    made,
                    &source,
                    destination,
                    cx,
                ),
                Err(error) => {
                    viewer.record(json!({"event": "optimize-save-failed", "code": error.code}));
                    if let Some((_, dialog)) = viewer.optimize_dialog() {
                        dialog.state =
                            State::Notice("optimizePdf.notice.failedTitle", error.message, None);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The copy of `source` at generation `made` is on disk.
    fn optimize_written(
        &mut self,
        sizes: (u64, u64),
        made: u64,
        source: &std::path::Path,
        destination: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let (original, optimized) = sizes;
        self.record(
            json!({"event": "optimize-saved", "original": original, "optimized": optimized,
            "name": destination.file_name().unwrap_or_default().to_string_lossy()}),
        );
        let current = self.shared().is_some_and(|shared| {
            let shared = shared.read(cx);
            candidate_is_current(
                Some(made),
                shared.generation,
                shared.dirty(),
                &shared.destination(),
                source,
            )
        });
        if current {
            self.controls.dialog = None;
            // The tab continues with the smaller file; the source stays as it was.
            self.open(destination, cx);
            return;
        }
        // Edited meanwhile: the copy is saved, and the tab keeps the edits.
        let strings = &cx.global::<Settings>().active.strings;
        let sizes = strings
            .text("optimizePdf.savedSizes")
            .replace("{original}", &strings.format_bytes(original))
            .replace("{optimized}", &strings.format_bytes(optimized))
            .replace("{percent}", &optimize::reduction(original, optimized));
        if let Some((_, dialog)) = self.optimize_dialog() {
            dialog.state = State::Notice("optimizePdf.successTitle", sizes, None);
        }
        cx.notify();
    }

    pub(super) fn optimize_overlay(
        &self,
        shell: &Dialog,
        dialog: &OptimizeDialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let strings = &active.strings;
        let theme = Theme::new(active.dark);
        let dirty = self.shared().is_some_and(|shared| shared.read(cx).dirty());
        let mut description = format!(
            "{} {}",
            text(cx, "optimizePdf.dialogDescription"),
            text(cx, "optimizePdf.guarantee")
        );
        // The summary BASE shows above the presets (`documentFacts`, `compositionSummary`).
        let summary = match &dialog.inspection {
            None => text(cx, "optimizePdf.summary.inspecting"),
            Some(None) => text(cx, "optimizePdf.summary.inspectFailed"),
            Some(Some(found)) => {
                let mut parts = vec![
                    strings.format_bytes(found.file_bytes),
                    strings.count("optimizePdf.summary.pages", found.page_count as usize),
                ];
                if found.image_count == 0 {
                    parts.push(text(cx, "optimizePdf.summary.noImages"));
                } else {
                    if found.total_bytes > 0 {
                        parts.push(text(cx, "optimizePdf.summary.imageShare").replace(
                            "{percent}",
                            &format!("{}", (found.image_share() * 100.).round()),
                        ));
                    }
                    if let Some(dpi) = found.median_dpi {
                        parts.push(
                            text(cx, "optimizePdf.summary.dpi")
                                .replace("{dpi}", &format!("{}", dpi.round())),
                        );
                    }
                    for (count, key) in [
                        (found.flate_count, "optimizePdf.summary.flateImages"),
                        (found.jpeg_count, "optimizePdf.summary.jpegImages"),
                        (
                            found.monochrome_count,
                            "optimizePdf.summary.monochromeImages",
                        ),
                    ] {
                        if count > 0 {
                            parts.push(text(cx, key).replace("{count}", &count.to_string()));
                        }
                    }
                    if found.scanned_pages > 0 {
                        parts.push(strings.count(
                            "optimizePdf.summary.scannedPages",
                            found.scanned_pages as usize,
                        ));
                    }
                    if found.partial {
                        parts.push(text(cx, "optimizePdf.summary.partial"));
                    }
                }
                parts.join(" · ")
            }
        };
        description = format!("{description}\n{summary}");
        let recommended = dialog.inspected().and_then(|found| found.recommended);
        let mut extra = None;
        let row_ids = dialog.rows();
        let rows: Vec<(String, String, String)> = row_ids
            .iter()
            .map(|row| {
                let (kind, rest) = row.split_once(':').unwrap_or((row.as_str(), ""));
                let custom = dialog.custom.as_ref();
                let on_off = |on: bool| if on { "✓" } else { "—" }.to_owned();
                let (label, value) = match kind {
                    "preset" => {
                        let index = PRESETS.iter().position(|(id, _)| *id == rest).unwrap_or(0);
                        let mut value = if index == dialog.preset && custom.is_none() {
                            "●".to_owned()
                        } else {
                            "○".to_owned()
                        };
                        if Some(index) == recommended {
                            value = format!("{} {value}", text(cx, "optimizePdf.recommended"));
                        }
                        (strings.text(PRESETS[index].1).to_owned(), value)
                    }
                    "customize" => (
                        text(cx, "optimizePdf.custom.toggle"),
                        on_off(custom.is_some()),
                    ),
                    "mode" => (
                        text(cx, "optimizePdf.custom.compression"),
                        text(
                            cx,
                            if custom.is_some_and(|v| v.lossy) {
                                "optimizePdf.custom.modeLossy"
                            } else {
                                "optimizePdf.custom.modeLossless"
                            },
                        ),
                    ),
                    "dpi" => (
                        text(cx, "optimizePdf.custom.maxDpi"),
                        custom.and_then(|v| v.max_dpi).map_or_else(
                            || text(cx, "optimizePdf.custom.keepOriginal"),
                            |dpi| {
                                text(cx, "optimizePdf.custom.dpiOption")
                                    .replace("{dpi}", &dpi.to_string())
                            },
                        ),
                    ),
                    "scale" => {
                        let scale = custom.map_or(1., |v| v.image_scale);
                        let value = if (scale - 1.).abs() < 0.005 {
                            text(cx, "optimizePdf.custom.scaleOriginal")
                        } else {
                            text(cx, "optimizePdf.custom.scaleOption")
                                .replace("{percent}", &format!("{}", (scale * 100.).round()))
                        };
                        (text(cx, "optimizePdf.custom.imageScale"), value)
                    }
                    "color" => (
                        text(cx, "optimizePdf.custom.color"),
                        text(
                            cx,
                            match custom.map_or(0, |v| v.color) {
                                1 => "optimizePdf.custom.colorGrayscale",
                                2 => "optimizePdf.custom.colorBlackAndWhite",
                                _ => "optimizePdf.custom.colorOriginal",
                            },
                        ),
                    ),
                    "quality" => {
                        // Quality does not apply to lossless or 1-bit output (`isQualityDisabled`).
                        let applies = custom.is_some_and(|v| v.lossy && v.color != 2);
                        let value = custom
                            .filter(|_| applies)
                            .map_or("—".to_owned(), |v| v.jpeg_quality.to_string());
                        (text(cx, "optimizePdf.custom.quality"), value)
                    }
                    "scope" => (
                        text(cx, "optimizePdf.custom.scope"),
                        text(
                            cx,
                            if custom.is_none_or(|v| v.all) {
                                "optimizePdf.custom.scopeAll"
                            } else {
                                "optimizePdf.custom.scopeEmbeddedImagesOnly"
                            },
                        ),
                    ),
                    "flate" => (
                        text(cx, "optimizePdf.custom.recompressFlateImages"),
                        on_off(custom.is_some_and(|v| v.recompress_flate)),
                    ),
                    "lossless-images" => (
                        text(cx, "optimizePdf.custom.losslessImageOptimization"),
                        on_off(custom.is_some_and(|v| v.lossless_images)),
                    ),
                    "thumbnails" => (
                        text(cx, "optimizePdf.custom.stripThumbnails"),
                        on_off(custom.is_some_and(|v| v.strip_thumbnails)),
                    ),
                    "pdfa" => (
                        text(cx, "optimizePdf.pdfa.acceptLabel"),
                        on_off(dialog.pdfa.as_ref().is_some_and(|(_, accepted)| *accepted)),
                    ),
                    "optimize" => (text(cx, "optimizePdf.optimizeAction"), String::new()),
                    "cancel-run" => (text(cx, "common.cancel"), "Esc".into()),
                    "save-copy" => (text(cx, "optimizePdf.saveCopyAction"), String::new()),
                    "compare" => {
                        let mut parts = rest.split(':');
                        let id = parts.next().unwrap_or_default();
                        let reduction = parts.next().unwrap_or_default();
                        let index = PRESETS
                            .iter()
                            .position(|(preset, _)| *preset == id)
                            .unwrap_or(0);
                        let current = matches!(&dialog.state, State::Ready(candidate, _)
                            if candidate.choice == Choice::Preset(index));
                        (
                            format!(
                                "{} · {}",
                                text(cx, "optimizePdf.ready.comparePresets"),
                                strings.text(PRESETS[index].1)
                            ),
                            match (current, reduction.is_empty()) {
                                (true, _) => format!("● -{reduction}"),
                                (false, false) => format!("-{reduction}"),
                                _ => String::new(),
                            },
                        )
                    }
                    "inspect" => (
                        text(cx, "optimizePdf.ready.inspectSample"),
                        on_off(rest == "true"),
                    ),
                    "try" => {
                        let index = PRESETS
                            .iter()
                            .position(|(preset, _)| *preset == rest)
                            .unwrap_or(0);
                        (
                            text(cx, "optimizePdf.ready.tryPreset")
                                .replace("{preset}", strings.text(PRESETS[index].1)),
                            String::new(),
                        )
                    }
                    "suggest" => (
                        text(
                            cx,
                            if rest == "switchToHighQuality" {
                                "optimizePdf.notice.tryHighQuality"
                            } else {
                                "optimizePdf.notice.customize"
                            },
                        ),
                        String::new(),
                    ),
                    "adjust" => (text(cx, "optimizePdf.adjustAction"), String::new()),
                    "cancel" => (text(cx, "common.cancel"), "Esc".into()),
                    _ => (text(cx, "common.close"), "Esc".into()),
                };
                (kind.to_owned(), label, value)
            })
            .collect();
        let status = if let Some(reason) = dialog.ineligible() {
            let key = match reason {
                "signed" => "optimizePdf.ineligible.signed",
                "encrypted" => "optimizePdf.ineligible.encrypted",
                _ => "optimizePdf.ineligible.xfa",
            };
            Some((
                format!(
                    "{}: {}",
                    text(cx, "optimizePdf.ineligible.title"),
                    text(cx, key)
                ),
                true,
            ))
        } else {
            match &dialog.state {
                State::Running(_, done, total) => {
                    let phase = text(cx, "optimizePdf.progress.optimizing");
                    Some((
                        if *total > 0 {
                            format!(
                                "{phase} {}%",
                                (u64::from(*done) * 100 / u64::from(*total)).min(99)
                            )
                        } else {
                            text(cx, "optimizePdf.progress.preparing")
                        },
                        false,
                    ))
                }
                State::Saving => Some((text(cx, "optimizePdf.dirtyNote"), false)),
                State::Ready(candidate, _) => {
                    let sizes = text(cx, "optimizePdf.ready.sizes")
                        .replace("{original}", &strings.format_bytes(candidate.original))
                        .replace("{optimized}", &strings.format_bytes(candidate.optimized));
                    let reduction = text(cx, "optimizePdf.ready.reduction").replace(
                        "{percent}",
                        &optimize::reduction(candidate.original, candidate.optimized),
                    );
                    let mut line = format!(
                        "{} · {sizes} ({reduction}), {}. {}",
                        text(cx, "optimizePdf.ready.title"),
                        strings.count(
                            "optimizePdf.ready.pagesOptimized",
                            candidate.optimized_pages as usize
                        ),
                        text(cx, "optimizePdf.ready.switchNote")
                    );
                    if candidate.minimal_savings() {
                        line = format!(
                            "{line}\n{}: {}",
                            text(cx, "optimizePdf.ready.minimalLossyTitle"),
                            text(cx, "optimizePdf.ready.minimalLossyMessage")
                        );
                    }
                    if let Some(preview) = &dialog.preview {
                        extra = Some(preview_element(preview, theme, cx));
                    }
                    Some((line, false))
                }
                State::Notice(title, message, _) => {
                    Some((format!("{}: {message}", strings.text(title)), true))
                }
                State::Choosing => match &dialog.pdfa {
                    Some((level, _)) => Some((
                        format!(
                            "{} {}",
                            text(cx, "optimizePdf.pdfa.title").replace("{level}", level),
                            text(cx, "optimizePdf.pdfa.description").replace("{level}", level)
                        ),
                        true,
                    )),
                    None if dirty => Some((text(cx, "optimizePdf.dirtyNote"), false)),
                    None => None,
                },
            }
        };
        let max_body_height = (f32::from(window.viewport_size().height) - 220.0).max(160.0);
        let mut list = div()
            .id("optimize-rows")
            .role(Role::Group)
            .flex()
            .flex_col()
            .gap_1()
            .min_h_0()
            .max_h(px(max_body_height))
            .overflow_y_scroll()
            .track_scroll(&shell.scroll);
        let mut body_count = 0usize;
        let mut footer_buttons: Vec<(usize, ButtonKind, String)> = Vec::new();
        for (index, (kind, label, value)) in rows.into_iter().enumerate() {
            let footer_kind = match kind.as_str() {
                "optimize" | "save-copy" => Some(ButtonKind::Primary),
                "adjust" | "cancel-run" | "cancel" | "close" => Some(ButtonKind::Secondary),
                _ => None,
            };
            if let Some(button_kind) = footer_kind {
                footer_buttons.push((index, button_kind, label));
                continue;
            }
            body_count += 1;
            let selected = index == shell.selected;
            list = list.child(
                div()
                    .id(("optimize-row", index))
                    .role(Role::Button)
                    .aria_label(SharedString::from(format!("{label} {value}")))
                    .aria_selected(selected)
                    .when(selected, |s| s.bg(theme.selected).aria_active_descendant())
                    .flex()
                    .justify_between()
                    .items_center()
                    .rounded_md()
                    .px_2()
                    .py_2()
                    .gap_3()
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.selected))
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .child(div().min_w_0().whitespace_normal().child(label))
                    .child(div().flex_none().text_color(theme.primary).child(value))
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        if let Some(dialog) = &mut viewer.controls.dialog {
                            dialog.selected = index;
                        }
                        viewer.activate_row(index, 1, window, cx)
                    })),
            );
        }
        // Keep footer buttons in natural modal order (secondary actions left, primary action right).
        footer_buttons
            .sort_by_key(|(index, kind, _)| (matches!(kind, ButtonKind::Primary), *index));
        let footer_selected = footer_buttons
            .iter()
            .position(|(index, _, _)| *index == shell.selected);
        let entity = cx.entity();
        let on_dismiss = entity.clone();
        let mut modal = crate::ui::Dialog::new(&shell.focus, text(cx, "optimizePdf.title"))
            .description(description)
            .width(if extra.is_some() { 720. } else { 520. })
            .keyboard(false)
            .selected(footer_selected)
            .on_dismiss(text(cx, "common.close"), move |window, cx| {
                on_dismiss.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            });
        for (index, kind, label) in footer_buttons {
            let entity = entity.clone();
            modal = modal.button(crate::ui::DialogButton::new(
                kind,
                label,
                move |window, cx| {
                    entity.update(cx, |viewer, cx| {
                        if let Some(dialog) = &mut viewer.controls.dialog {
                            dialog.selected = index;
                        }
                        viewer.activate_row(index, 1, window, cx)
                    })
                },
            ));
        }
        if body_count > 0 {
            modal = modal.child(list);
        }
        if let Some((line, warning)) = status {
            modal = modal.child(
                div()
                    .id("optimize-status")
                    .role(if warning { Role::Alert } else { Role::Status })
                    .aria_label(SharedString::from(line.clone()))
                    .text_color(if warning { theme.warning } else { theme.text })
                    .whitespace_normal()
                    .child(line),
            );
        }
        modal.children(extra).into_any_element()
    }
}

/// The source page and the copy's, side by side (`PdfOptimizePreviewCompare.vue`).
fn preview_element(preview: &Preview, theme: Theme, cx: &App) -> AnyElement {
    let page = preview.pages.get(preview.at).copied().unwrap_or(1);
    let label = |key: &'static str| text(cx, key);
    let caption = format!(
        "{} {page} ({} / {})",
        label("optimizePdf.preview.page"),
        preview.at + 1,
        preview.pages.len()
    );
    let side = |key: &'static str, image: Option<Arc<RenderImage>>| {
        let name = label(key);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(div().text_sm().text_color(theme.muted).child(name.clone()))
            .child(match image {
                Some(image) => img(image)
                    .w_full()
                    .h(px(260.))
                    .object_fit(gpui::ObjectFit::Contain)
                    .into_any_element(),
                None => div()
                    .h(px(260.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.muted)
                    .child(label("optimizePdf.preview.loading"))
                    .into_any_element(),
            })
    };
    let (before, after) = match &preview.images {
        Some((before, after)) => (Some(before.clone()), Some(after.clone())),
        None => (None, None),
    };
    div()
        .id("optimize-preview")
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_sm().child(SharedString::from(caption)))
        .child(
            div()
                .flex()
                .gap_2()
                .child(side("optimizePdf.preview.before", before))
                .child(side("optimizePdf.preview.after", after)),
        )
        .into_any_element()
}

/// Whether a ready candidate at `made` generation still belongs to the unchanged `expected_source`
/// at `generation` (PR-X07: checked both before and after the destination chooser).
fn candidate_is_current(
    made: Option<u64>,
    generation: u64,
    dirty: bool,
    current_source: &std::path::Path,
    expected_source: &std::path::Path,
) -> bool {
    made == Some(generation) && !dirty && current_source == expected_source
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn candidate_is_rejected_when_generation_or_dirty_changes_after_chooser() {
        let src = PathBuf::from("/tmp/book.pdf");
        assert!(candidate_is_current(Some(4), 4, false, &src, &src));
        assert!(
            !candidate_is_current(None, 4, false, &src, &src),
            "missing candidate must refuse save"
        );
        assert!(
            !candidate_is_current(Some(4), 5, false, &src, &src),
            "generation change while chooser was open must refuse save"
        );
        assert!(
            !candidate_is_current(Some(4), 4, true, &src, &src),
            "unsaved edits made while chooser was open must refuse save"
        );
        assert!(
            !candidate_is_current(Some(4), 4, false, Path::new("/tmp/other.pdf"), &src),
            "destination change while chooser was open must refuse save"
        );
    }

    #[gpui::test]
    fn a_copy_saved_after_an_edit_leaves_the_tab_on_its_document(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("optimize-stale", cx);
        let path = |cx: &App| view.read(cx).shared().unwrap().read(cx).destination();
        let source = cx.read(path);
        let copy = dir.join("sample-optimized.pdf");
        std::fs::copy(&source, &copy).unwrap();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let generation = viewer.shared().unwrap().read(cx).generation;
                // The document moved on while the copy was written.
                viewer.optimize_written((200, 100), generation + 1, &source, copy.clone(), cx);
                let (_, dialog) = viewer.optimize_dialog().expect("the report");
                assert!(matches!(
                    &dialog.state,
                    State::Notice("optimizePdf.successTitle", message, None)
                        if message.contains("50%")
                ));
            });
        });
        cx.run_until_parked();
        assert_eq!(cx.read(path), source);
        let _ = std::fs::remove_dir_all(dir);
    }
}
