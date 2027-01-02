//! OCR, page operations, files, exports, printing and the page image (`useDocumentWorkspaceAgent.ts`,
//! `createDocumentAgentFilePageHistoryActions.ts`, `createDocumentAgentPageImageCapture.ts`). Each runs
//! the command the toolbar or menu runs; one that goes on after its step answers through a `Wait`.
use super::{PageReceipt, Run, Viewer, Wait, completed, later};
use crate::{
    assistant::limits::{CAPTURE_TIMEOUT, EXTRACTION_TIMEOUT, OCR_TIMEOUT, PAGE_OP_TIMEOUT},
    jobs::files,
    ocr::{
        chooser::{
            PageRange, Policy, Preprocessing, Quality, Segmentation, Settings as OcrSettings,
        },
        registry,
        session::{self as ocr_session, Outcome, Run as OcrRun, Status},
    },
    pilot_edit::Margins,
    shell::{catalog::Command as Reader, commands::Action, settings::Settings},
};
use gpui::{App, Context, Window};
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// The longer side of a captured full page, in pixels.
const CAPTURE_EDGE: f64 = 1600.0;
const REPLACE_ALL_UNACKNOWLEDGED: &str = "replace-all OCR requires replaceAllAcknowledged=true";

fn number(input: &Map<String, Value>, key: &str) -> Option<f64> {
    input.get(key)?.as_f64().filter(|n| n.is_finite())
}

fn pages_input(input: &Map<String, Value>, id: &str, total: u32) -> Result<Vec<u32>, String> {
    let pages: Option<Vec<f64>> = input
        .get("pages")
        .and_then(Value::as_array)
        .map(|pages| {
            pages
                .iter()
                .map(|p| p.as_f64().filter(|n| n.is_finite()))
                .collect()
        })
        .and_then(|pages: Option<Vec<f64>>| pages);
    let pages = pages.filter(|p| !p.is_empty()).ok_or_else(|| {
        format!("{id} requires input.pages with one or more one-based page numbers.")
    })?;
    let mut out = Vec::new();
    for page in pages {
        let page = crate::assistant::mcp::page_number(Some(page), u64::from(total), id)? as u32;
        if !out.contains(&page) {
            out.push(page);
        }
    }
    Ok(out)
}

fn margins_input(input: &Map<String, Value>, id: &str) -> Result<Margins, String> {
    let margins = input.get("margins").and_then(Value::as_object);
    let side = |key: &str| margins.and_then(|m| number(m, key));
    let physical = margins.and_then(|m| m.get("physical"));
    match (side("top"), side("right"), side("bottom"), side("left")) {
        (Some(top), Some(right), Some(bottom), Some(left))
            if physical.is_none_or(Value::is_boolean) =>
        {
            let margins = Margins {
                top,
                bottom,
                left,
                right,
            };
            margins.valid().then_some(margins)
        }
        _ => None,
    }
    .ok_or_else(|| {
        format!("{id} requires non-negative numeric crop margins: top, right, bottom, and left.")
    })
}

/// The normalized crop `capture_page_image` asks for: left, top, width, height.
fn crop_input(input: &Map<String, Value>) -> Result<[f64; 4], String> {
    if ["x", "y", "width", "height"]
        .iter()
        .any(|k| input.contains_key(*k))
    {
        let unit = |v: Option<f64>, fallback: f64| v.unwrap_or(fallback).clamp(0.0, 1.0);
        let positive = |v: Option<f64>, fallback: f64| {
            let v = unit(v, fallback);
            if v > 0.0 { v } else { fallback }
        };
        let x = unit(number(input, "x"), 0.0);
        let y = unit(number(input, "y"), 0.0);
        let right = (x + positive(number(input, "width"), 1.0)).clamp(0.0, 1.0);
        let bottom = (y + positive(number(input, "height"), 1.0)).clamp(0.0, 1.0);
        if right <= x || bottom <= y {
            return Err("document.capture_page_image crop must have a positive normalized width and height.".into());
        }
        return Ok([x, y, right - x, bottom - y]);
    }
    match input
        .get("region")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .unwrap_or("full")
    {
        "full" => Ok([0.0, 0.0, 1.0, 1.0]),
        "top" => Ok([0.0, 0.0, 1.0, 0.35]),
        "bottom" => Ok([0.0, 0.65, 1.0, 0.35]),
        "left" => Ok([0.0, 0.0, 0.5, 1.0]),
        "right" => Ok([0.5, 0.0, 0.5, 1.0]),
        "center" => Ok([0.2, 0.2, 0.6, 0.6]),
        _ => Err(
            "document.capture_page_image region must be full, top, bottom, left, right, or center."
                .into(),
        ),
    }
}

/// The OCR options an agent may set (`parseAgentOcrRunOptions`), applied over the document's.
#[derive(Debug)]
struct OcrOptions {
    page_range: Option<PageRange>,
    custom: Option<String>,
    languages: Option<Vec<&'static str>>,
    quality: Option<Quality>,
    preprocessing: Option<Preprocessing>,
    segmentation: Option<Segmentation>,
    policy: Option<Policy>,
    acknowledged: Option<bool>,
    open: bool,
}

fn ocr_options(input: &Map<String, Value>) -> Result<OcrOptions, String> {
    let text = |key: &str| input.get(key).and_then(Value::as_str);
    let languages = match input.get("languages") {
        None => None,
        Some(Value::Array(codes)) => {
            let mut out: Vec<&'static str> = Vec::new();
            for code in codes {
                let language = code.as_str().and_then(registry::language).ok_or_else(|| {
                    format!("languages contains an unsupported OCR language: {code}")
                })?;
                if out.contains(&language.code) {
                    return Err("languages must not repeat a language".into());
                }
                out.push(language.code);
            }
            if out.is_empty() {
                return Err("languages must name at least one OCR language".into());
            }
            if out.len() > registry::MAX_LANGUAGES_PER_PAGE {
                return Err(format!(
                    "languages allows at most {} OCR languages per run",
                    registry::MAX_LANGUAGES_PER_PAGE
                ));
            }
            Some(out)
        }
        Some(_) => return Err("languages must be an array of OCR language codes".into()),
    };
    let segmentation = match input.get("pageSegmentationMode") {
        None => None,
        Some(mode) => Some(match mode.as_u64() {
            Some(3) => Segmentation::Auto,
            Some(6) => Segmentation::SingleBlock,
            Some(11) => Segmentation::SparseText,
            _ => {
                return Err("pageSegmentationMode must be 3 (automatic), 6 (one block of text) or 11 (scattered text)".into());
            }
        }),
    };
    let acknowledged = match input.get("replaceAllAcknowledged") {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err("replaceAllAcknowledged must be a boolean".into()),
    };
    Ok(OcrOptions {
        page_range: match text("pageRange") {
            Some("all") => Some(PageRange::All),
            Some("current") => Some(PageRange::Current),
            Some("custom") => Some(PageRange::Custom),
            _ => None,
        },
        custom: text("customRange").map(str::to_owned),
        languages,
        quality: Quality::ALL
            .into_iter()
            .find(|q| Some(q.id()) == text("qualityProfile")),
        preprocessing: Preprocessing::ALL
            .into_iter()
            .find(|p| Some(p.id()) == text("preprocessingMode")),
        segmentation,
        policy: Policy::ALL
            .into_iter()
            .find(|p| Some(p.id()) == text("supersessionPolicy")),
        acknowledged,
        open: input.get("open").and_then(Value::as_bool).unwrap_or(true),
    })
}

/// The parse steps of these handlers, which run before a dry run answers.
pub(super) fn parse(
    viewer: &Viewer,
    id: &str,
    input: &Map<String, Value>,
    cx: &App,
) -> Result<(), String> {
    let total = viewer.pages().len() as u32;
    match id {
        "document.capture_page_image" => {
            if let Some(page) = number(input, "page").or_else(|| number(input, "pageNumber")) {
                crate::assistant::mcp::page_number(Some(page), u64::from(total), id)?;
            }
            crop_input(input)?;
        }
        "page_ops.crop" => {
            pages_input(input, id, total)?;
            margins_input(input, id)?;
        }
        "page_ops.remove_crop" => {
            pages_input(input, id, total)?;
        }
        "ocr.start" => {
            let options = ocr_options(input)?;
            if options.custom.is_some()
                && options
                    .page_range
                    .or_else(|| viewer.shared().map(|s| s.read(cx).ocr.settings.page_range))
                    != Some(PageRange::Custom)
            {
                return Err("customRange requires pageRange custom.".into());
            }
        }
        _ => {}
    }
    Ok(())
}

fn strings(cx: &App) -> &crate::shell::catalog::Strings {
    &cx.global::<Settings>().active.strings
}

/// `createAgentOcrSnapshot`: OCR in `status`, with the settings the dialog has and those of its run.
fn ocr_snapshot(
    status: &Status,
    settings: &OcrSettings,
    run: Option<&OcrRun>,
    (page, total_pages): (usize, usize),
    cx: &App,
) -> Value {
    let strings = strings(cx);
    let active = matches!(status, Status::Running(_) | Status::Applying);
    let (label, _) = ocr_session::progress(status, strings);
    let (phase, done, total) = match status {
        Status::Running(crate::ocr::run::Phase::Processing { done, total }) => {
            ("processing", *done, *total)
        }
        Status::Running(crate::ocr::run::Phase::Preparing) => ("preparing", 0, 0),
        Status::Running(crate::ocr::run::Phase::Models(_)) => ("models", 0, 0),
        Status::Running(crate::ocr::run::Phase::FinishPicture) => ("waiting", 0, 0),
        Status::Running(crate::ocr::run::Phase::Stopping) => ("stopping", 0, 0),
        Status::Running(crate::ocr::run::Phase::Validating) => ("validating", 0, 0),
        Status::Applying => ("applying", 0, 0),
        _ => ("idle", 0, 0),
    };
    let (outcome, error) = match status {
        Status::Finished(Outcome::Applied { .. }) => (Value::from("applied"), Value::Null),
        Status::Finished(Outcome::NothingToDo { .. }) => {
            (Value::from("no-pages-to-process"), Value::Null)
        }
        Status::Finished(Outcome::Cancelled) => (Value::from("cancelled"), Value::Null),
        Status::Finished(changed @ (Outcome::Changed | Outcome::FileChanged)) => (
            Value::from("document-changed"),
            ocr_session::outcome(changed, strings, false).0.into(),
        ),
        Status::Finished(Outcome::Failed { code, .. }) => {
            (Value::from("failed"), code.clone().into())
        }
        _ => (Value::Null, Value::Null),
    };
    let form = |settings: &OcrSettings| {
        json!({
        "pageRange": match settings.page_range { PageRange::All => "all", PageRange::Current => "current", PageRange::Custom => "custom" },
        "customRange": settings.custom, "selectedLanguages": settings.languages,
        "qualityProfile": settings.quality.id(), "preprocessingMode": settings.preprocessing.id(),
        "pageSegmentationMode": settings.segmentation.mode(), "supersessionPolicy": settings.policy.id(),
        })
    };
    let draft = form(settings);
    // A run keeps the settings it was admitted with, whatever the dialog edits since.
    let settings_of = |shown: bool| match run {
        Some(run) if shown => form(&run.settings),
        _ => Value::Null,
    };
    let model_download = match status {
        Status::Running(crate::ocr::run::Phase::Models(Some(download))) => json!({
            "languageCode": download.model,
            "receivedBytes": download.received,
            "totalBytes": download.total,
            "attempt": download.attempt,
            "maxAttempts": download.max_attempts,
            "retrying": download.retrying,
        }),
        _ => Value::Null,
    };
    let applied = matches!(status, Status::Finished(Outcome::Applied { .. }));
    let mut out = draft.clone();
    let extra = json!({
        "isRunning": active, "phase": phase, "phaseLabel": label,
        "currentPage": page, "totalPages": total_pages,
        "processedCount": done, "progressCurrentPage": done, "progressTotalPages": total,
        "draftSettings": draft, "activeRunSettings": settings_of(active),
        "lastCompletedRunSettings": settings_of(applied),
        "hasWorkingCopy": true, "error": error, "modelDownload": model_download, "outcome": outcome,
        "lastRun": null, "hasResults": applied,
    });
    if let (Some(out), Value::Object(extra)) = (out.as_object_mut(), extra) {
        out.extend(extra);
    }
    out
}

impl Viewer {
    fn agent_djvu(&self) -> bool {
        matches!(
            self.document.as_ref().map(|d| &d.source),
            Some(super::super::Source::Djvu(_))
        )
    }

    pub(super) fn agent_rotate(
        &mut self,
        clockwise: bool,
        plan: super::rotation::Rotation,
        generation: u64,
        turn: &super::Turn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Run, String> {
        let action = if clockwise {
            Action::RotatePagesClockwise
        } else {
            Action::RotatePagesCounterclockwise
        };
        self.agent_page_op(
            turn,
            action,
            plan.reply(),
            window,
            cx,
            move |viewer, receipt, _, cx| {
                let op = crate::pilot_edit::PageOp::Rotate {
                    pages: plan.pages,
                    angle: plan.angle,
                };
                viewer.run_page_op_for(op, generation, Some(receipt), cx);
            },
        )
    }

    /// Starts `start`'s page operation when `action` is enabled and pages are there to act on. Its
    /// answer is the operation's own end, not what the document says later.
    fn agent_page_op(
        &mut self,
        turn: &super::Turn,
        action: Action,
        payload: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
        start: impl FnOnce(&mut Self, PageReceipt, &mut Window, &mut Context<Self>) + 'static,
    ) -> Result<Run, String> {
        if self.agent_djvu() {
            return Ok(Run::Done(json!({"ok": false, "blocked": true,
                "reason": "djvu-page-operations-disabled", "requiredAction": "page_ops.convert_to_pdf"})));
        }
        self.commit_inline_editors(window, cx);
        self.agent_enabled(action, window, cx)?;
        let timeout = match action {
            Action::ExtractPages => EXTRACTION_TIMEOUT,
            _ => PAGE_OP_TIMEOUT,
        };
        let (mut receipt, wait, commit) = PageReceipt::new(payload, timeout);
        receipt.turn = turn.clone();
        if self.editor.composing() {
            self.after_note(window, cx, move |viewer, window, cx| {
                if !receipt.stale(viewer, cx) {
                    start(viewer, receipt, window, cx)
                }
            });
        } else {
            start(self, receipt, window, cx);
        }
        Ok(Run::Change(wait, commit))
    }

    /// Runs `action`, a Save with its own receipt, and waits for how it ends.
    fn agent_save_wait(
        &mut self,
        action: Action,
        unfinished: &'static str,
        turn: &super::Turn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Wait, String> {
        let (mut receipt, wait) = super::super::editor::SaveReceipt::new(unfinished);
        receipt.turn = turn.clone();
        let target = self.agent_enabled(action, window, cx)?;
        let origin = (super::Origin::Agent, Some(receipt), None);
        self.dispatch_for(action, origin, target, None, window, cx);
        Ok(wait)
    }

    fn agent_export_wait(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Run, String> {
        self.clear_export_result();
        self.agent_dispatch(action, window, cx)?;
        let viewer = cx.entity();
        Ok(Run::Wait(Wait {
            poll: Box::new(move |cx| {
                let view = viewer.read(cx);
                if view.dialog_json_kind() == Some("output")
                    || view.controls.picking()
                    || view.exporting()
                {
                    return None;
                }
                Some(
                    view.export_result()
                        .unwrap_or_else(|| Err("The export did not complete.".into())),
                )
            }),
            timeout: PAGE_OP_TIMEOUT,
        }))
    }

    fn agent_maintenance(&self, kind: &str, cx: &App) -> Value {
        let tab = self.agent_tab(cx);
        let path = tab.path.map(|p| p.to_string_lossy().into_owned());
        json!({kind: true, "canSave": tab.dirty,
            "workingCopyPath": tab.read.and_then(|read| match read {
                super::AgentRead::Pdf { path, .. } => Some(path.to_string_lossy().into_owned()),
                super::AgentRead::Djvu { .. } => None,
            }),
            "originalPath": path})
    }

    /// The document's OCR as it is now.
    fn agent_ocr_snapshot(&self, cx: &App) -> Value {
        let Some(shared) = self.shared() else {
            return Value::Null;
        };
        let session = &shared.read(cx).ocr;
        let place = (self.page, self.pages().len());
        ocr_snapshot(
            &session.status,
            &session.settings,
            session.run.as_deref(),
            place,
            cx,
        )
    }

    fn agent_ocr_open(&self) -> bool {
        self.dialog_json_kind() == Some("ocr")
    }

    fn dialog_json_kind(&self) -> Option<&'static str> {
        self.controls.dialog_kind()
    }

    fn agent_ocr_status(&self, cx: &App) -> Value {
        let mut ocr = self.agent_ocr_snapshot(cx);
        ocr["isOpen"] = self.agent_ocr_open().into();
        json!({"ocrPopupOpen": self.agent_ocr_open(), "ocr": ocr})
    }

    /// `runOcrForAgent`: the options over the document's settings, then the run, answered when it ends.
    fn agent_ocr_start(
        &mut self,
        input: &Map<String, Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Run, String> {
        let options = ocr_options(input)?;
        let shared = self.shared().cloned().ok_or("No document is open.")?;
        let refuse = |viewer: &Viewer, error: String, cx: &App| {
            Ok(Run::Done(
                json!({"ok": false, "error": error, "ocr": viewer.agent_ocr_snapshot(cx)}),
            ))
        };
        if shared.read(cx).ocr.active() {
            return refuse(
                self,
                strings(cx).text("errors.ocr.alreadyRunning").to_owned(),
                cx,
            );
        }
        let mut settings = shared.update(cx, |document, cx| {
            document.ocr.offer_languages(cx);
            document.ocr.settings.clone()
        });
        if let Some(quality) = options.quality {
            settings.set_quality(quality);
        }
        if let Some(range) = options.page_range {
            settings.page_range = range;
        }
        if let Some(custom) = options.custom {
            settings.custom = custom;
        }
        let explicit = options.languages.is_some();
        if let Some(languages) = options.languages {
            settings.languages = languages;
        }
        if let Some(preprocessing) = options.preprocessing {
            settings.preprocessing = preprocessing;
        }
        if let Some(segmentation) = options.segmentation {
            settings.segmentation = segmentation;
        }
        if let Some(policy) = options.policy {
            settings.policy = policy;
        }
        if settings.policy == Policy::ReplaceAll && options.acknowledged != Some(true) {
            return refuse(self, REPLACE_ALL_UNACKNOWLEDGED.into(), cx);
        }
        let total = self.pages().len() as u32;
        let Some(pages) = settings.pages(self.page as u32, total) else {
            return refuse(
                self,
                strings(cx).text("errors.ocr.noValidPages").to_owned(),
                cx,
            );
        };
        if options.open && !self.agent_ocr_open() {
            let _ = self.agent_dispatch(Action::Reader(Reader::Ocr), window, cx);
        }
        let started = shared.update(cx, |document, cx| {
            let before = std::mem::replace(&mut document.ocr.settings, settings);
            let origin = explicit.then(|| {
                std::mem::replace(
                    &mut document.ocr.origin,
                    crate::ocr::session::Origin::Manual,
                )
            });
            let started = document.start_ocr(pages, cx);
            if started.is_err() {
                document.ocr.settings = before;
                if let Some(origin) = origin {
                    document.ocr.origin = origin;
                }
            }
            started.map(|run| {
                let request = Arc::new(run);
                document.ocr.awaited = Arc::downgrade(&request);
                request
            })
        });
        let run = match started {
            Ok(run) => run,
            Err(key) => return refuse(self, strings(cx).text(key).to_owned(), cx),
        };
        let place = (self.page, self.pages().len());
        let commit = run.commit.clone();
        let wait = Wait {
            poll: Box::new(move |cx| {
                // Holds the document until its run ends, even after its last view closed.
                let _ = &shared;
                let outcome = run.outcome()?;
                // Only what this run says: another one may go on by now, or the view may be gone.
                let status = Status::Finished(outcome.clone());
                let ocr = ocr_snapshot(&status, &run.settings, Some(&**run), place, cx);
                let strings = strings(cx);
                Some(Ok(match outcome {
                    Outcome::Applied { .. } => json!({"ok": true, "ocr": ocr}),
                    Outcome::NothingToDo { .. } => {
                        json!({"ok": true, "warning": strings.text("ocr.noPagesToProcess"), "ocr": ocr})
                    }
                    Outcome::Failed { .. } | Outcome::Changed | Outcome::FileChanged => {
                        json!({"ok": false, "error": ocr["error"], "ocr": ocr})
                    }
                    _ => {
                        json!({"ok": false, "error": strings.text("errors.ocr.incomplete"), "ocr": ocr})
                    }
                }))
            }),
            timeout: OCR_TIMEOUT,
        };
        Ok(Run::Change(wait, commit))
    }

    /// Stops OCR as the reader's Stop does and answers what became of the finished pages.
    fn agent_ocr_cancel(&mut self, cx: &mut Context<Self>) -> Run {
        let Some(shared) = self.shared().cloned() else {
            return Run::Done(json!({"ok": false}));
        };
        let ocr = &shared.read(cx).ocr;
        let Some(run) = ocr.run.clone().filter(|_| ocr.assistant_may_cancel()) else {
            return Run::Done(json!({
                "ok": false,
                "error": strings(cx).text("errors.ocr.cancel"),
                "cancel": {"canceled": false, "reason": "not-running"},
                "ocr": self.agent_ocr_snapshot(cx),
            }));
        };
        shared.update(cx, |document, cx| document.stop_ocr(cx));
        let commit = run.commit.clone();
        let viewer = cx.entity();
        let wait = Wait {
            poll: Box::new(move |cx| {
                let outcome = run.outcome()?;
                let stopped = match outcome {
                    Outcome::Applied { outline } if outline.stopped_before.is_some() => {
                        Some(outline)
                    }
                    _ => None,
                };
                let mut cancel = json!({
                    "canceled": stopped.is_some() || *outcome == Outcome::Cancelled,
                    "pagesWithText": stopped.map_or(0, |stopped| stopped.with_text),
                    "result": ocr_session::outcome(outcome, strings(cx), false).0,
                });
                if matches!(outcome, Outcome::Applied { .. }) {
                    cancel["undo"] = "history.undo removes the added text in one step.".into();
                }
                let ocr = viewer.read(cx).agent_ocr_snapshot(cx);
                Some(Ok(json!({"ok": true, "cancel": cancel, "ocr": ocr})))
            }),
            timeout: OCR_TIMEOUT,
        };
        Run::Change(wait, commit)
    }

    /// `captureAgentPageImage`: the page, or a part of it, rendered from the tab's revision at the
    /// view's rotation without navigating the tab.
    fn agent_capture(
        &self,
        input: &Map<String, Value>,
        cx: &mut Context<Self>,
    ) -> Result<Run, String> {
        use crate::output::capture::{Page, Plan};
        if self.agent_djvu() {
            return Err("document.capture_page_image requires a rendered PDF viewer.".into());
        }
        let number = self.agent_page_input(input, "document.capture_page_image")?;
        let [left, top, width, height] = crop_input(input)?;
        let pdf = self.pages()[number - 1];
        let rotation = (pdf.rotation + self.rotation) % 360;
        let (_, w, h) = crate::layout::page_transform(pdf.view_box, pdf.user_unit, 1.0, rotation);
        let scale = (CAPTURE_EDGE / w.max(h).max(1.0)).min(4.0);
        let (matrix, w, h) =
            crate::layout::page_transform(pdf.view_box, pdf.user_unit, scale, rotation);
        let (w, h) = (w.round() as i64, h.round() as i64);
        let area = [
            (left * w as f64).round() as i64,
            (top * h as f64).round() as i64,
            ((left + width) * w as f64).round() as i64,
            ((top + height) * h as f64).round() as i64,
        ];
        let plan = Plan::freeze(
            area,
            std::iter::once(Page {
                number: number as u32,
                bounds: [0, 0, w, h],
                matrix,
            }),
        )
        .map_err(|e| e.message)?
        .ok_or_else(|| format!("document.capture_page_image could not capture page {number}."))?;
        let source = self.output_source(cx).ok_or_else(|| {
            format!("document.capture_page_image could not capture page {number}.")
        })?;
        let tile = self.options.tile;
        let (answer, wait) = later(CAPTURE_TIMEOUT);
        files::run_detached(
            source.destination.clone(),
            cx.background_executor(),
            move || {
                let stop = crate::jobs::Stop::default();
                let result = plan
                    .render(&source, tile, &stop)
                    .map_err(|e| e.message)
                    .map(|crate::output::capture::Captured { png, .. }| {
                        use base64::Engine as _;
                        json!({"pageNumber": number,
                            "crop": {"x": left, "y": top, "width": width, "height": height},
                            "image": {"mimeType": "image/png", "sizeBytes": png.len(),
                                "data": base64::engine::general_purpose::STANDARD.encode(&png)}})
                    });
                answer.send(result);
            },
        );
        Ok(Run::Wait(wait))
    }

    pub(super) fn agent_job(
        &mut self,
        id: &str,
        input: &Map<String, Value>,
        turn: &super::Turn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Run, String> {
        let done = |value: Value| Ok(Run::Done(value));
        match id {
            "ocr.open_popup" => {
                if !self.agent_ocr_open() {
                    self.agent_dispatch(Action::Reader(Reader::Ocr), window, cx)?;
                }
                done(json!({"ocrPopupOpen": self.agent_ocr_open()}))
            }
            "ocr.status" => done(self.agent_ocr_status(cx)),
            "ocr.start" => self.agent_ocr_start(input, window, cx),
            "ocr.cancel" => Ok(self.agent_ocr_cancel(cx)),
            "document.capture_page_image" => self.agent_capture(input, cx),
            "file.save_as" => Ok(Run::Wait(self.agent_save_wait(
                Action::Reader(Reader::SaveAs),
                "Save As did not complete.",
                turn,
                window,
                cx,
            )?)),
            "file.repair_save" | "file.optimize_for_interaction" => {
                let (kind, mut wait) = if id == "file.repair_save" {
                    let unfinished = "Repair save did not complete.";
                    (
                        "repaired",
                        self.agent_save_wait(Action::RepairAndSave, unfinished, turn, window, cx)?,
                    )
                } else {
                    let action = Action::Reader(Reader::OptimizePdfForInteraction);
                    let unfinished = "PDF optimization did not complete.";
                    let mut wait = self.agent_save_wait(action, unfinished, turn, window, cx)?;
                    wait.timeout = OCR_TIMEOUT;
                    ("optimized", wait)
                };
                let viewer = cx.entity();
                Ok(Run::Wait(Wait {
                    poll: Box::new(move |cx| {
                        let end = (wait.poll)(cx)?;
                        let status = viewer.read(cx).agent_maintenance(kind, cx);
                        Some(end.map(|end| completed(status, end)))
                    }),
                    timeout: wait.timeout,
                }))
            }
            "file.print" => {
                self.agent_dispatch(Action::Reader(Reader::Print), window, cx)?;
                done(json!({}))
            }
            "file.print_current_page" => {
                self.agent_dispatch(Action::Reader(Reader::PrintCurrentPage), window, cx)?;
                done(json!({}))
            }
            "export.docx" => {
                if self.exporting_docx() {
                    return Err("A DOCX export is already running.".into());
                }
                self.agent_export_wait(Action::Reader(Reader::ExportDocx), window, cx)
            }
            "export.images" => self.agent_export_wait(Action::ExportImages, window, cx),
            "export.multi_page_tiff" => self.agent_export_wait(Action::ExportTiff, window, cx),
            "page_ops.delete_selected" | "page_ops.extract_selected" => {
                let delete = id == "page_ops.delete_selected";
                let targets = self.selected_page_targets();
                if !delete && targets.pages.is_empty() {
                    return Err("Select pages before running this action.".into());
                }
                let payload = json!({"selectedPages": targets.pages.iter().map(|p| p + 1).collect::<Vec<_>>()});
                let action = if delete {
                    Action::DeletePages
                } else {
                    Action::ExtractPages
                };
                self.agent_page_op(
                    turn,
                    action,
                    payload,
                    window,
                    cx,
                    move |viewer, receipt, window, cx| {
                        if delete {
                            viewer.delete_pages(targets, Some(receipt), cx);
                        } else {
                            viewer.request_extract_pages(targets, Some(receipt), window, cx);
                        }
                    },
                )
            }
            "page_ops.insert_pages" => {
                let total = self.pages().len() as u32;
                let after = match number(input, "afterPage") {
                    None => total,
                    Some(n) if n.fract() == 0.0 && n >= 0.0 && n <= f64::from(total) => n as u32,
                    _ => {
                        return Err(format!(
                            "afterPage must be a whole number from 0 to {total}."
                        ));
                    }
                };
                let shown = self.shown_generation();
                self.agent_page_op(
                    turn,
                    Action::InsertPagesAfter,
                    json!({}),
                    window,
                    cx,
                    move |viewer, receipt, _, cx| {
                        viewer.insert_pages_at(after, false, shown, Some(receipt), cx);
                    },
                )
            }
            "page_ops.crop" | "page_ops.remove_crop" => {
                let crop = Action::Reader(Reader::Crop);
                let pages = pages_input(input, id, self.pages().len() as u32)?;
                let zero_based = pages.iter().map(|p| p - 1).collect();
                let (margins, payload) = if id == "page_ops.crop" {
                    (
                        Some(margins_input(input, id)?),
                        json!({"pages": pages, "margins": input.get("margins"), "cropped": true}),
                    )
                } else {
                    (None, json!({"pages": pages, "cropRemoved": true}))
                };
                let shown = self.shown_generation();
                let start = move |viewer: &mut Viewer,
                                  receipt,
                                  _: &mut Window,
                                  cx: &mut Context<Viewer>| {
                    viewer.crop_pages(zero_based, margins, shown, Some(receipt), cx);
                };
                self.agent_page_op(turn, crop, payload, window, cx, start)
            }
            "page_ops.convert_to_pdf" => {
                if self.agent_djvu() {
                    self.agent_dispatch(Action::ConvertDjvu, window, cx)?;
                } else {
                    self.agent_dispatch(Action::Reader(Reader::OpenFile), window, cx)?;
                }
                done(
                    json!({"showConvertDialog": self.dialog_json_kind() == Some("output") || self.converting()}),
                )
            }
            _ => Err(format!("Unsupported EVB agent action: {id}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn inputs_are_refused_with_the_typescript_reasons() {
        assert_eq!(
            crop_input(&object(json!({"region": "bottom"}))).unwrap(),
            [0.0, 0.65, 1.0, 0.35]
        );
        assert_eq!(
            crop_input(&object(json!({"x": 0.5, "width": 0.9}))).unwrap(),
            [0.5, 0.0, 0.5, 1.0]
        );
        assert!(crop_input(&object(json!({"region": "middle"}))).is_err());
        for pages in [json!([0, 2.9, 999]), json!([1, 2.9]), json!([1, 5])] {
            assert!(pages_input(&object(json!({"pages":pages})), "page_ops.crop", 4).is_err());
        }
        assert_eq!(
            pages_input(&object(json!({"pages": [2, 2, 3]})), "page_ops.crop", 4).unwrap(),
            [2, 3]
        );
        assert_eq!(
            pages_input(&object(json!({"pages": []})), "page_ops.crop", 4).unwrap_err(),
            "page_ops.crop requires input.pages with one or more one-based page numbers."
        );
        assert!(
            margins_input(
                &object(json!({"margins": {"top": 1, "right": 2, "bottom": 3, "left": -1}})),
                "page_ops.crop"
            )
            .is_err()
        );
        assert!(
            ocr_options(&object(json!({"pageSegmentationMode": 7})))
                .unwrap_err()
                .contains("3 (automatic), 6 (one block of text) or 11")
        );
        for mode in Segmentation::ALL {
            let input = object(json!({"pageSegmentationMode": mode.mode().unwrap_or(3)}));
            assert!(ocr_options(&input).unwrap().segmentation == Some(mode));
        }
        assert!(ocr_options(&object(json!({"languages": ["xx"]}))).is_err());
        let options = ocr_options(&object(
            json!({"languages": ["eng", "deu"], "pageRange": "current", "open": false}),
        ))
        .unwrap();
        assert_eq!(options.languages.unwrap(), ["eng", "deu"]);
        assert!(!options.open);
    }

    #[gpui::test]
    fn ocr_status_shares_the_readers_advice_for_each_conflict(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |_, _, cx| {
            for (conflict, key) in [
                (Outcome::Changed, "errors.ocr.documentChanged"),
                (Outcome::FileChanged, "errors.ocr.fileChanged"),
            ] {
                let status = ocr_snapshot(
                    &Status::Finished(conflict),
                    &OcrSettings::default(),
                    None,
                    (1, 1),
                    cx,
                );
                assert_eq!(status["outcome"], "document-changed");
                assert_eq!(status["error"], strings(cx).text(key));
            }
        });
    }

    #[gpui::test]
    fn ocr_snapshot_reports_model_download_progress(cx: &mut gpui::TestAppContext) {
        use crate::ocr::{models::Progress, run::Phase};

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            let settings = OcrSettings::default();
            let active = ocr_snapshot(
                &Status::Running(Phase::Models(Some(Progress {
                    model: "fra",
                    received: 2_500_000,
                    total: 10_000_000,
                    attempt: 1,
                    max_attempts: 3,
                    retrying: false,
                }))),
                &settings,
                None,
                (1, 5),
                cx,
            );
            assert_eq!(active["isRunning"], true);
            assert_eq!(active["phase"], "models");
            assert_eq!(
                active["modelDownload"],
                json!({
                    "languageCode": "fra",
                    "receivedBytes": 2_500_000,
                    "totalBytes": 10_000_000,
                    "attempt": 1,
                    "maxAttempts": 3,
                    "retrying": false,
                })
            );

            let retrying = ocr_snapshot(
                &Status::Running(Phase::Models(Some(Progress {
                    model: "fra",
                    received: 0,
                    total: 10_000_000,
                    attempt: 2,
                    max_attempts: 3,
                    retrying: true,
                }))),
                &settings,
                None,
                (1, 5),
                cx,
            );
            assert_eq!(retrying["modelDownload"]["attempt"], 2);
            assert_eq!(retrying["modelDownload"]["retrying"], true);

            let preparing = ocr_snapshot(
                &Status::Running(Phase::Models(None)),
                &settings,
                None,
                (1, 5),
                cx,
            );
            assert_eq!(preparing["modelDownload"], Value::Null);

            let processing = ocr_snapshot(
                &Status::Running(Phase::Processing { done: 2, total: 5 }),
                &settings,
                None,
                (1, 5),
                cx,
            );
            assert_eq!(processing["modelDownload"], Value::Null);
        });
    }

    #[gpui::test]
    fn a_refused_ocr_request_leaves_the_users_settings(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("agent-ocr-refused-settings", cx);
        let input = object(
            json!({"pageSegmentationMode": 11, "qualityProfile": "accurate",
            "preprocessingMode": "clean", "supersessionPolicy": "missing-only", "open": false}),
        );
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let shared = viewer.shared().cloned().unwrap();
                shared.update(cx, |document, cx| document.ocr.offer_languages(cx));
                let before = shared.read(cx).ocr.settings.clone();
                assert!(before.segmentation == Segmentation::Auto);
                let Ok(Run::Done(answer)) =
                    viewer.agent_action("ocr.start", &input, false, window, cx)
                else {
                    panic!("the document cannot be edited, so OCR must be refused");
                };
                // The refusal comes from the start itself, after the request was read.
                assert_eq!(
                    answer["error"],
                    strings(cx).text("errors.ocr.noDocument"),
                    "{answer}"
                );
                assert!(shared.read(cx).ocr.settings == before);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn save_as_reports_cancel_and_refused_copy_on_clean_document(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("agent-save-as-outcome", cx);
        let source = dir.join("sample.pdf");
        let before = std::fs::read(&source).unwrap();
        let copy = dir.join("copy.pdf");
        for choice in [None, Some(copy.clone())] {
            let mut wait = cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    assert!(!viewer.agent_tab(cx).dirty);
                    match viewer
                        .agent_action("file.save_as", &Map::new(), false, window, cx)
                        .expect("Save As starts")
                    {
                        Run::Wait(wait) => wait,
                        _ => panic!("expected Wait"),
                    }
                })
            });
            assert!(cx.did_prompt_for_new_path());
            assert!(cx.update(|_, cx| (wait.poll)(cx)).is_none());
            cx.simulate_new_path_selection(|_| choice.clone());
            cx.run_until_parked();
            let outcome = cx
                .update(|_, cx| (wait.poll)(cx))
                .expect("Save As must settle");
            assert!(
                outcome.is_err(),
                "cancelled or refused Save As must fail: {outcome:?}"
            );
            assert_eq!(std::fs::read(&source).unwrap(), before);
            assert!(!copy.exists());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn save_as_waits_for_protection_confirmation(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("agent-save-as-protected", cx);
        let mut wait = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer
                    .shared()
                    .unwrap()
                    .update(cx, |shared, _| shared.protected = true);
                match viewer
                    .agent_action("file.save_as", &Map::new(), false, window, cx)
                    .expect("Save As starts")
                {
                    Run::Wait(wait) => wait,
                    _ => panic!("expected Wait"),
                }
            })
        });
        assert!(!cx.did_prompt_for_new_path());
        assert!(cx.update(|_, cx| (wait.poll)(cx)).is_none());
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.dismiss(window, cx)));
        assert!(
            cx.update(|_, cx| (wait.poll)(cx))
                .expect("dismiss settles")
                .is_err()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A tab on `sample.pdf`, a real PDF of four pages, with a store to publish through.
    fn stored_tab<'a>(
        name: &str,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        std::path::PathBuf,
        gpui::Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
    ) {
        tab_with(name, cx, blank_pages, |store, source| {
            crate::pilot_edit::PilotEdit::new(source.to_owned(), Some(store.clone()))
        })
    }

    fn blank_pages(path: &std::path::Path) {
        std::fs::write(path, crate::whiteboard::build_blank_pdf(4)).unwrap();
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn capture_reads_another_page_without_moving_the_reader(cx: &mut gpui::TestAppContext) {
        use crate::viewport::Zoom;
        use base64::Engine as _;
        // Only page two has a red right half.
        let write = |path: &std::path::Path| {
            let ink = "1 0 0 rg 306 0 306 792 re f";
            let mut objects = vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 >>".into(),
            ];
            for n in 1..=4 {
                let content = if n == 2 { "/Contents 7 0 R" } else { "" };
                objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> {content} >>"));
            }
            objects.push(format!(
                "<< /Length {} >>\nstream\n{ink}\nendstream",
                ink.len()
            ));
            crate::pilot_edit::page_process_tests::write_pdf(path, objects);
        };
        let (dir, view, cx) = tab_with("capture-page", cx, write, |store, path| {
            crate::pilot_edit::PilotEdit::new(path.to_owned(), Some(store.clone()))
        });
        for (continuous, visible) in [(true, true), (false, true), (false, false)] {
            for region in ["full", "right"] {
                let mut wait = cx.update(|window, cx| {
                    view.update(cx, |v, cx| {
                        v.set_pane_visible(visible);
                        v.continuous = continuous;
                        v.page = 1;
                        v.zoom = Zoom::Manual(1.75);
                        v.scroll.left = 17.;
                        v.scroll.top = 93.;
                        v.rail.selection.set([3]);
                        let input = object(json!({"page":2,"region":region}));
                        let Run::Wait(wait) = v
                            .agent_action("document.capture_page_image", &input, false, window, cx)
                            .unwrap()
                        else {
                            panic!("capture must start")
                        };
                        assert_eq!(
                            (v.page, v.scroll.left, v.scroll.top, v.zoom),
                            (1, 17., 93., Zoom::Manual(1.75))
                        );
                        assert_eq!(v.selected_page_targets().pages, [2]);
                        assert_eq!(v.pane_visible, visible);
                        wait
                    })
                });
                cx.run_until_parked();
                let reply = cx.update(|_, cx| (wait.poll)(cx)).unwrap().unwrap();
                assert_eq!(reply["pageNumber"], 2);
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(reply["image"]["data"].as_str().unwrap())
                    .unwrap();
                let image = image::load_from_memory(&bytes).unwrap().into_rgb8();
                let width = if region == "full" { 1236 } else { 618 };
                assert_eq!(image.dimensions(), (width, 1600));
                assert_eq!(image.get_pixel(width * 3 / 4, 800).0, [255, 0, 0]);
                let left = if region == "full" {
                    [255, 255, 255]
                } else {
                    [255, 0, 0]
                };
                assert_eq!(image.get_pixel(width / 4, 800).0, left);
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// As `stored_tab`, with the edit state `edits` makes of the store and the file.
    fn tab_with<'a>(
        name: &str,
        cx: &'a mut gpui::TestAppContext,
        write: impl FnOnce(&std::path::Path),
        edits: impl FnOnce(&crate::store::Store, &std::path::Path) -> crate::pilot_edit::PilotEdit,
    ) -> (
        std::path::PathBuf,
        gpui::Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
    ) {
        use crate::viewport::tab::tests::{install, test_tab};
        use crate::workspace::document::SharedDocument;

        let dir = crate::store::testing::scratch(name);
        let source = dir.join("sample.pdf");
        write(&source);
        let revision = crate::engine::file_revision(&source).unwrap();
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        install(cx, None, Some(store.clone()));
        cx.update(crate::field::install);
        cx.update(|cx| cx.global_mut::<Settings>().active.optimize_pdf_on_save_as = false);
        let grant = crate::application::grant::Grant::acquire(source.clone()).unwrap();
        let mut edits = edits(&store, &source);
        edits.import(vec![], &revision).unwrap();
        let (host, cx) = cx.add_window_view(|window, cx| {
            let shared =
                cx.new(|cx| SharedDocument::new(source.clone(), revision.clone(), Some(edits), cx));
            let view = cx.new(|cx| {
                let mut viewer = test_tab(name, shared, &grant, window, cx);
                viewer.document.as_mut().unwrap().revision = revision.clone().into();
                viewer
            });
            crate::viewport::chrome::ChromeViewerHost::new(view, window, cx)
        });
        let view = cx.update(|_, cx| host.read(cx).viewer());
        cx.refresh().unwrap();
        cx.run_until_parked();
        (dir, view, cx)
    }

    #[gpui::test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn deleting_a_sheet_retires_its_card_even_if_the_next_note_has_the_same_name(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::pilot_edit::{NoteDraft, PilotEdit, page_process_tests::write_pdf};
        use crate::shell::commands::Origin;
        use crate::viewport::tab::tests::{install, test_options};
        use std::time::{Duration, Instant};

        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(&dir.path().join("store")).unwrap();
        install(cx, Some(dir.path().to_owned()), Some(store));
        cx.update(crate::field::install);
        let path = dir.path().join("notes.pdf");
        write_pdf(&path, vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Annots [5 0 R] >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Annots [6 0 R] >>".into(),
            "<< /Type /Annot /Subtype /Text /P 3 0 R /Rect [30 500 50 520] /NM (N) /Contents (Alpha) >>".into(),
            "<< /Type /Annot /Subtype /Text /P 4 0 R /Rect [30 500 50 520] /NM (N) /Contents (Beta) >>".into(),
        ]);
        let (view, cx) = cx
            .add_window_view(|window, cx| Viewer::new(test_options(), "notes".into(), window, cx));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |v, cx| v.open_path(path.clone(), cx));
        });
        let settle = |cx: &mut gpui::VisualTestContext, pages: usize| {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                if cx.read(|cx| {
                    let v = view.read(cx);
                    v.pages().len() == pages
                        && v.editable()
                        // Start stays, and Save with it off, until the first page is painted.
                        && !v.keeping_start_while_opening(cx)
                        && !v.reopening()
                        && v.shared().is_some_and(|s| {
                            let doc = s.read(cx);
                            !doc.saving
                                && doc.generation == v.shown_generation()
                                && doc.pages_blocked().is_none()
                        })
                }) {
                    break;
                }
                assert!(Instant::now() < deadline, "waiting for {pages} pages");
                std::thread::yield_now();
            }
        };
        let open = |cx: &mut gpui::VisualTestContext, expected: &str| {
            cx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    let (_, edits) = v.edit_snapshot().unwrap();
                    let note = NoteDraft::editing(edits.get("N").unwrap()).unwrap();
                    assert_eq!(note.text, expected);
                    v.edit_draft(note, window, cx);
                })
            });
            cx.run_until_parked();
        };
        let save = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    v.run_action(Action::Reader(Reader::Save), Origin::Keyboard, window, cx);
                })
            });
        };
        settle(cx, 2);
        open(cx, "Alpha");
        cx.simulate_input("!");
        save(cx);
        settle(cx, 2);
        assert_eq!(
            PilotEdit::read_annotations(&path).unwrap()[0].fields["contents"],
            "Alpha!"
        );
        assert_eq!(cx.read(|cx| view.read(cx).open_note_texts(cx)), ["Alpha!"]);
        let _receipt = cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.rail.selection.toggle(1);
                v.agent_action("page_ops.delete_selected", &Map::new(), false, window, cx)
                    .unwrap()
            })
        });
        settle(cx, 1);
        assert!(cx.read(|cx| view.read(cx).open_note_texts(cx)).is_empty());
        open(cx, "Beta");
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        });
        assert_eq!(cx.read(|cx| view.read(cx).open_note_texts(cx)), ["Beta"]);

        for (redo, pages, expected) in [(false, 2, "Alpha!"), (true, 1, "Beta")] {
            cx.update(|_, cx| view.update(cx, |v, cx| v.history(redo, cx)));
            settle(cx, pages);
            assert!(cx.read(|cx| view.read(cx).open_note_texts(cx)).is_empty());
            open(cx, expected);
        }
        save(cx);
        settle(cx, 1);
        let notes = PilotEdit::read_annotations(&path).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].fields["contents"], "Beta");
    }

    /// Starts the assistant's Save As and returns its pending answer.
    fn start_save_as(view: &gpui::Entity<Viewer>, cx: &mut gpui::VisualTestContext) -> Wait {
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                match viewer
                    .agent_action("file.save_as", &Map::new(), false, window, cx)
                    .unwrap()
                {
                    Run::Wait(wait) => wait,
                    _ => panic!("expected Wait"),
                }
            })
        })
    }

    /// "Save a Copy…" spares the protected original: picking that very file, by its own name or
    /// through a link, asks once more, and a refusal leaves it alone.
    #[gpui::test]
    fn a_copy_saved_over_the_protected_original_asks_first(cx: &mut gpui::TestAppContext) {
        use crate::{store::witness::approval, workspace::session::Session};

        let (dir, view, cx) = stored_tab("agent-save-as-over-protected", cx);
        let source = dir.join("sample.pdf");
        let original = std::fs::read(&source).unwrap();
        let before = approval(&source).unwrap();
        view.update(cx, |viewer, cx| {
            viewer
                .shared()
                .unwrap()
                .update(cx, |shared, _| shared.protected = true);
        });
        let kind =
            |cx: &mut gpui::VisualTestContext| cx.update(|_, cx| view.read(cx).dialog_json_kind());

        // The first question is for the copy. Continue goes on to the picker.
        let mut wait = start_save_as(&view, cx);
        assert_eq!(kind(cx), Some("unprotected"));
        view.update_in(cx, |viewer, window, cx| viewer.activate_row(2, window, cx));
        let picks = [
            source.clone(),
            #[cfg(unix)]
            {
                let link = dir.join("link.pdf");
                std::os::unix::fs::symlink(&source, &link).unwrap();
                link
            },
        ];
        for (n, picked) in picks.into_iter().enumerate() {
            if n > 0 {
                wait = start_save_as(&view, cx);
            }
            cx.run_until_parked();
            assert!(cx.did_prompt_for_new_path());
            cx.simulate_new_path_selection(|_| Some(picked));
            cx.run_until_parked();
            assert_eq!(kind(cx), Some("unprotected"));
            assert!(cx.update(|_, cx| (wait.poll)(cx)).is_none());
            view.update_in(cx, |viewer, window, cx| viewer.dismiss(window, cx));
            cx.run_until_parked();
            assert!(
                cx.update(|_, cx| (wait.poll)(cx))
                    .expect("a refusal settles")
                    .is_err()
            );
            assert_eq!(kind(cx), None);
            assert_eq!(std::fs::read(&source).unwrap(), original);
            assert_eq!(approval(&source).unwrap(), before, "never written");
        }

        // The reader may still decide to write over it.
        let _gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());
        let mut wait = start_save_as(&view, cx);
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| Some(source.clone()));
        cx.run_until_parked();
        view.update_in(cx, |viewer, window, cx| viewer.activate_row(3, window, cx));
        cx.run_until_parked();
        assert_eq!(kind(cx), None);
        assert!(
            cx.update(|_, cx| (wait.poll)(cx))
                .expect("publication settles")
                .is_ok()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_copy_saved_over_the_renamed_original_asks_first(cx: &mut gpui::TestAppContext) {
        copy_over_the_renamed_original("agent-save-as-over-renamed", false, false, cx);
    }

    #[gpui::test]
    fn a_copy_saved_over_the_renamed_original_asks_first_after_recovery(
        cx: &mut gpui::TestAppContext,
    ) {
        copy_over_the_renamed_original("agent-save-as-over-recovered", true, false, cx);
    }

    #[gpui::test]
    fn a_copy_saved_over_the_original_on_another_volume_asks_first(cx: &mut gpui::TestAppContext) {
        copy_over_the_renamed_original("agent-save-as-over-volume", false, true, cx);
    }

    /// The protected original stays known when it is renamed while it is open, or moved to another volume,
    /// which gives it another file id and can round its time: a copy saved over it there asks first.
    fn copy_over_the_renamed_original(
        name: &str,
        recovered: bool,
        other_volume: bool,
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{pilot_edit::protected_tests::decrypted, store::witness::approval};

        let (dir, view, cx) = tab_with(name, cx, blank_pages, |store, source| {
            decrypted(store, source, recovered)
        });
        let renamed = dir.join("renamed.pdf");
        let other = dir.join("other.pdf");
        std::fs::write(&other, b"%PDF-1.7 another file").unwrap();
        let source = dir.join("sample.pdf");
        if other_volume {
            std::fs::write(&renamed, std::fs::read(&source).unwrap()).unwrap();
            // FAT keeps even seconds.
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
            let file = std::fs::File::options().write(true).open(&renamed).unwrap();
            file.set_modified(time).unwrap();
            drop(file);
            std::fs::remove_file(source).unwrap();
        } else {
            std::fs::rename(source, &renamed).unwrap();
        }
        let original = std::fs::read(&renamed).unwrap();
        let before = approval(&renamed).unwrap();

        let mut wait = start_save_as(&view, cx);
        view.update_in(cx, |viewer, window, cx| {
            assert_eq!(viewer.dialog_json_kind(), Some("unprotected"));
            viewer.activate_row(2, window, cx)
        });
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| Some(renamed.clone()));
        cx.run_until_parked();
        view.update_in(cx, |viewer, window, cx| {
            assert_eq!(viewer.dialog_json_kind(), Some("unprotected"), "{name}");
            let shared = viewer.shared().unwrap().read(cx);
            let fact = approval(&other).unwrap();
            assert!(!shared.is_own_file(&other, fact.as_deref()));
            viewer.dismiss(window, cx);
        });
        cx.run_until_parked();
        assert!(
            cx.update(|_, cx| (wait.poll)(cx))
                .expect("a refusal settles")
                .is_err()
        );
        assert_eq!(std::fs::read(&renamed).unwrap(), original);
        assert_eq!(approval(&renamed).unwrap(), before, "never written");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The window closed while the picker was open: nobody can answer the second question, so the
    /// assistant hears why and the original stays.
    #[gpui::test]
    fn a_question_without_a_window_settles_the_assistant(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = stored_tab("agent-save-as-no-window", cx);
        let source = dir.join("sample.pdf");
        let original = std::fs::read(&source).unwrap();
        view.update(cx, |viewer, cx| {
            viewer
                .shared()
                .unwrap()
                .update(cx, |shared, _| shared.protected = true);
        });
        let mut wait = start_save_as(&view, cx);
        view.update_in(cx, |viewer, window, cx| viewer.activate_row(2, window, cx));
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(source.clone()));
        cx.run_until_parked();
        let error = cx
            .cx
            .update(|cx| (wait.poll)(cx))
            .expect("the wait settles")
            .unwrap_err();
        assert!(error.contains("no window can ask"), "{error}");
        assert_eq!(std::fs::read(&source).unwrap(), original);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn save_as_reports_success_only_after_copy_is_written(cx: &mut gpui::TestAppContext) {
        use crate::{viewport::tab::tests::PAGE, workspace::session::Session};

        let (dir, view, cx) = stored_tab("agent-save-as-copy", cx);
        let source = dir.join("sample.pdf");
        let copy = dir.join("copy.pdf");
        let original = std::fs::read(&source).unwrap();
        let gate = cx.update(|_, cx| cx.global::<Session>().readers.push_open_gate());
        let mut wait = start_save_as(&view, cx);
        assert!(cx.did_prompt_for_new_path());
        assert!(cx.update(|_, cx| (wait.poll)(cx)).is_none());
        assert!(!copy.exists());
        cx.simulate_new_path_selection(|_| Some(copy.clone()));
        cx.run_until_parked();
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert_eq!(std::fs::read(&copy).unwrap(), original);
        assert!(
            cx.update(|_, cx| (wait.poll)(cx))
                .expect("publication settles")
                .is_ok()
        );
        let _reader = cx.update(|_, cx| {
            cx.global::<Session>()
                .readers
                .inert_pdf_pages(copy.clone(), vec![PAGE; 4])
        });
        gate.send(Ok(())).unwrap();
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn extract_selected_reports_error_on_cancel_and_waits_for_finish_extract_pages(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::output::pdf_copy::{PdfCopy, disturb_next_write};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("extract-cancel", cx);
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        cx.update(|_, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store = Some(store);
        });
        let mut wait = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.rail.selection.toggle(1);
                let doc = viewer.document.as_mut().unwrap();
                doc.reader = crate::viewport::reader::Readers::default()
                    .inert_pdf_catalog(doc.path.clone(), doc.pages[0], json!({"hasMetadata": true}))
                    .reader;
                let Run::Change(mut pending, _) = viewer
                    .agent_action("page_ops.extract_selected", &Map::new(), false, window, cx)
                    .unwrap()
                else {
                    panic!()
                };
                assert_eq!(viewer.controls.dialog_kind(), Some("extract"));
                assert!((pending.poll)(cx).is_none());
                viewer.dismiss(window, cx);
                assert!((pending.poll)(cx).unwrap().is_err());
                let doc = viewer.document.as_mut().unwrap();
                doc.reader = crate::viewport::reader::Readers::default()
                    .inert_pdf_catalog(doc.path.clone(), doc.pages[0], json!({}))
                    .reader;
                match viewer
                    .agent_action("page_ops.extract_selected", &Map::new(), false, window, cx)
                    .expect("extract_selected should start")
                {
                    Run::Change(wait, _) => wait,
                    _ => panic!("expected Change"),
                }
            })
        });
        assert!(cx.did_prompt_for_new_path());
        let worker = crate::workspace::document::EXTRACTION_WAIT;
        assert!(wait.timeout > worker, "it ends before the worker answers");
        assert!(
            cx.update(|_, cx| (wait.poll)(cx)).is_none(),
            "must stay pending while picker is open"
        );
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        let outcome = cx
            .update(|_, cx| (wait.poll)(cx))
            .expect("cancel must settle wait");
        assert!(
            outcome.is_err(),
            "cancelled extract must return Err, got {outcome:?}"
        );

        // The worker's answer settles it, whatever it is.
        let selected = json!({"selectedPages": [1]});
        let (ok_receipt, mut ok_wait, commit) = PageReceipt::new(selected.clone(), PAGE_OP_TIMEOUT);
        let (err_receipt, mut err_wait, _) = PageReceipt::new(selected.clone(), PAGE_OP_TIMEOUT);
        let (lost_receipt, mut lost_wait, _) = PageReceipt::new(selected.clone(), PAGE_OP_TIMEOUT);
        let ended = |result| gpui::Task::ready(result);
        let saved = dir.join("extracted.pdf");
        view.update(cx, |viewer, cx| {
            assert!((ok_wait.poll)(cx).is_none());
            let written = crate::output::pdf_copy::Written {
                losses: Vec::new(),
                signature_warning: false,
                lost_rights: false,
                path: saved,
                content: String::new(),
            };
            viewer.follow_extraction(ended(Ok(written)), Some(ok_receipt), cx);
            let full = crate::engine::Error::new("io", "disk full");
            viewer.follow_extraction(ended(Err(full)), Some(err_receipt), cx);
            let lost = crate::engine::Error::new("extract", "no answer")
                .with_reason(crate::engine::UserReason::PublicationUncertain);
            viewer.follow_extraction(ended(Err(lost)), Some(lost_receipt), cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(
                (ok_wait.poll)(cx).unwrap().unwrap(),
                json!({"selectedPages": [1]})
            );
            assert!((err_wait.poll)(cx).unwrap().is_err());
            let told = (lost_wait.poll)(cx).unwrap().unwrap_err();
            assert!(told.starts_with("Result unknown"), "{told}");
            assert!(commit.get().is_none(), "an extraction changes nothing");
        });
        // What the writer itself says of a file it could not settle.
        for (is_kept, named) in [(true, "over (original).pdf"), (false, "over.pdf")] {
            let folder = dir.join(format!("over-{is_kept}"));
            std::fs::create_dir(&folder).unwrap();
            let (staged, target) = (dir.join("staged.pdf"), folder.join("over.pdf"));
            std::fs::write(&staged, b"new-bytes").unwrap();
            std::fs::write(&target, b"old-bytes").unwrap();
            let words = Default::default();
            let store = dir.join("export-store");
            let copy = PdfCopy::select(target, &[], &store, &words).unwrap();
            disturb_next_write(&folder, is_kept);
            let error = copy.write(&staged, &words).unwrap_err();
            crate::store::drill::testing::clear();
            let (receipt, mut wait, _) = PageReceipt::new(selected.clone(), PAGE_OP_TIMEOUT);
            view.update(cx, |viewer, cx| {
                viewer.follow_extraction(gpui::Task::ready(Err(error)), Some(receipt), cx);
            });
            cx.run_until_parked();
            let told = cx.update(|_, cx| (wait.poll)(cx)).unwrap().unwrap_err();
            assert!(
                told.starts_with("Result unknown") && told.contains(named),
                "{told}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn export_actions_wait_for_completion_and_fail_on_dialog_cancel(cx: &mut gpui::TestAppContext) {
        for action_id in ["export.docx", "export.images", "export.multi_page_tiff"] {
            let (dir, view, cx) = crate::viewport::tab::tests::editable_tab(action_id, cx);
            let mut wait = cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    match viewer
                        .agent_action(action_id, &Map::new(), false, window, cx)
                        .expect("export action should start")
                    {
                        Run::Wait(wait) => wait,
                        _ => panic!("expected Wait"),
                    }
                })
            });
            assert!(
                cx.update(|_, cx| (wait.poll)(cx)).is_none(),
                "{action_id}: must stay pending while dialog or picker is active"
            );
            // Dismiss dialog or cancel picker -> must report error, not early success.
            if cx.did_prompt_for_new_path() {
                cx.simulate_new_path_selection(|_| None);
                cx.run_until_parked();
            } else {
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| viewer.dismiss(window, cx));
                });
            }
            let cancelled = cx
                .update(|_, cx| (wait.poll)(cx))
                .expect("cancelling export must settle wait");
            assert!(
                cancelled.is_err(),
                "{action_id}: cancelled export must return Err, got {cancelled:?}"
            );

            // While running it stays pending, and settles Ok(()) only once running finishes with Ok.
            let mut wait = cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let wait = match viewer
                        .agent_action(action_id, &Map::new(), false, window, cx)
                        .expect("export action should start again")
                    {
                        Run::Wait(wait) => wait,
                        _ => panic!("expected Wait"),
                    };
                    viewer.dismiss(window, cx);
                    viewer.set_exporting_for_test(true);
                    wait
                })
            });
            if cx.did_prompt_for_new_path() {
                cx.simulate_new_path_selection(|_| None);
                cx.run_until_parked();
            }
            assert!(
                cx.update(|_, cx| (wait.poll)(cx)).is_none(),
                "{action_id}: must stay pending while export is running"
            );
            let finished = cx.update(|_, cx| {
                view.update(cx, |viewer, _| {
                    viewer.set_exporting_for_test(false);
                    viewer.set_export_result_for_test(Some(Ok(json!({}))));
                });
                (wait.poll)(cx)
            });
            assert_eq!(finished.unwrap().unwrap(), json!({}));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    fn assistant_docx_start_does_not_cancel_the_readers_export(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("agent-docx-running", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let stop = viewer.start_docx_for_test();
                let result =
                    viewer.agent_action("export.docx", &serde_json::Map::new(), false, window, cx);
                assert!(
                    !stop.stopped(),
                    "the Assistant cancelled the reader's export"
                );
                assert!(result.is_err());
                assert!(viewer.exporting_docx());
                assert_eq!(viewer.dialog_kind(), None);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn assistant_ocr_never_silently_ignores_a_custom_range(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("agent-ocr-scope", cx);
        cx.executor().allow_parking();
        cx.update(|window, cx| {
            let shared = view.read(cx).shared().cloned().unwrap();
            view.update(cx, |viewer, cx| {
                let mut input =
                    object(json!({"customRange":"2","replaceAllAcknowledged":true,"open":false}));
                for mode in [None, Some("all"), Some("current")] {
                    if let Some(mode) = mode {
                        input.insert("pageRange".into(), mode.into());
                    }
                    for dry in [true, false] {
                        assert!(
                            viewer
                                .agent_action("ocr.start", &input, dry, window, cx)
                                .is_err(),
                            "mode {mode:?}, preview {dry}"
                        );
                        assert!(!shared.read(cx).ocr.active());
                    }
                }
                shared.update(cx, |doc, _| doc.ocr.settings.page_range = PageRange::Custom);
                input.remove("pageRange");
                assert!(
                    viewer
                        .agent_action("ocr.start", &input, true, window, cx)
                        .is_ok()
                );
                shared.update(cx, |doc, _| doc.ocr.settings.page_range = PageRange::All);
                input.insert("pageRange".into(), "custom".into());
                assert!(
                    viewer
                        .agent_action("ocr.start", &input, true, window, cx)
                        .is_ok()
                );
                assert!(matches!(
                    viewer.agent_action("ocr.start", &input, false, window, cx),
                    Ok(Run::Change(..))
                ));
                assert_eq!(
                    shared
                        .read(cx)
                        .ocr
                        .run
                        .as_ref()
                        .unwrap()
                        .pages
                        .numbers()
                        .collect::<Vec<_>>(),
                    [2]
                );
                shared.update(cx, |doc, _| doc.ocr.cancel());
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_ocr_request_is_answered_and_stopped_by_its_own_run(cx: &mut gpui::TestAppContext) {
        use crate::ocr::{chooser::Pages, run::Handle};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("agent-ocr-run", cx);
        // The real run ends on its own thread.
        cx.executor().allow_parking();
        let input = json!({"open": false, "replaceAllAcknowledged": true, "pageRange": "current"});
        let input = input.as_object().cloned().unwrap();
        // One step: no event of the real run arrives, so each run ends as written here.
        cx.update(|window, cx| {
            let shared = view.read(cx).shared().cloned().unwrap();
            shared.update(cx, |doc, _| {
                doc.ocr.sample = Some([2, 3]);
                doc.ocr.origin = ocr_session::Origin::Suggested(vec!["deu"]);
                doc.ocr.settings.languages = vec!["eng"];
            });
            let start = view.update(cx, |viewer, cx| {
                viewer.agent_action("ocr.start", &input, false, window, cx)
            });
            let Run::Change(mut first, _) = start.unwrap() else {
                panic!("expected Change");
            };
            let second = Handle::default();
            shared.update(cx, |document, _| {
                document.ocr.cancel();
                let run = document.ocr.run.clone().unwrap();
                let outcome = Outcome::Failed {
                    code: "first-run".into(),
                    outline: Default::default(),
                };
                document.ocr.end(&run, outcome);
                document.ocr.settings.languages = vec!["fra"];
                document.ocr.begin(OcrRun::new(
                    document.ocr.settings.clone(),
                    Pages::All { count: 1 },
                    second.clone(),
                ));
            });
            let mut cancel = |cx: &mut App| {
                view.update(cx, |viewer, cx| {
                    match viewer.agent_action("ocr.cancel", &Map::new(), false, window, cx) {
                        Ok(Run::Done(answer)) => answer,
                        Ok(Run::Change(..)) => json!({"ok": true}),
                        _ => panic!("expected an answer or a run to wait for"),
                    }
                })
            };
            // The first request has not heard its end: its cancel is not for the run after it.
            assert_eq!(cancel(cx)["ok"], false);
            assert!(!second.cancelled());
            // The second run still goes on, with other settings: the answer says nothing of it.
            let answer = (first.poll)(cx).unwrap().unwrap();
            assert_eq!(answer["error"], "first-run", "{answer}");
            let ocr = &answer["ocr"];
            assert_eq!(ocr["isRunning"], false, "{answer}");
            assert_eq!(ocr["outcome"], "failed", "{answer}");
            assert_eq!(ocr["error"], "first-run", "{answer}");
            assert_eq!(ocr["activeRunSettings"], Value::Null, "{answer}");
            assert_eq!(ocr["selectedLanguages"], json!(["deu"]), "{answer}");
            assert_eq!(
                ocr["draftSettings"]["selectedLanguages"],
                json!(["deu"]),
                "{answer}"
            );
            shared.update(cx, |document, _| {
                let run = document.ocr.run.clone().unwrap();
                document.ocr.end(&run, Outcome::Cancelled);
            });

            drop(first);
            shared.update(cx, |document, _| {
                document.ocr.begin(OcrRun::new(
                    document.ocr.settings.clone(),
                    Pages::All { count: 1 },
                    second.clone(),
                ));
            });
            assert_eq!(cancel(cx)["ok"], true);
            assert!(second.cancelled());
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
