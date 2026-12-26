//! A document's OCR: its chosen settings and its one run, which every view of the document shows
//! and none of them owns (Electron's "The document's OCR run: views show it, none of them owns it").
use super::{
    chooser::{Pages, Settings},
    models::{Models, State},
    registry,
    run::{Handle, LowConfidencePage, Outline, Phase},
};
use crate::{jobs::eta::Estimate, pilot_edit::Commit, shell::catalog::Strings};
use gpui::{App, Global};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, OnceLock, Weak},
};

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Cancelled,
    Applied {
        outline: Outline,
    },
    NothingToDo {
        outline: Outline,
    },
    /// The bytes the run read are no longer the document's: nothing was applied.
    Changed,
    Failed {
        code: String,
        outline: Outline,
    },
}

impl Outcome {
    pub fn low_confidence_pages(&self) -> &[super::run::LowConfidencePage] {
        match self {
            Self::Applied { outline } => &outline.low_confidence,
            _ => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Status {
    #[default]
    Idle,
    Running(Phase),
    /// The validated copy is being committed. A stop that reaches the store before the commit wins.
    Applying,
    Finished(Outcome),
}

/// One admitted run: what it was asked for, its own stop and its own ending. Whoever
/// started it keeps it, so a later run of the document never answers for it.
pub struct Run {
    pub settings: Settings,
    pub pages: Pages,
    /// What applying its result changed.
    pub commit: Commit,
    handle: Handle,
    outcome: OnceLock<Outcome>,
}

impl Run {
    pub fn new(settings: Settings, pages: Pages, handle: Handle) -> Arc<Self> {
        Arc::new(Self {
            settings,
            pages,
            commit: Commit::default(),
            handle,
            outcome: OnceLock::new(),
        })
    }

    /// How this run ended, or none while it goes on.
    pub fn outcome(&self) -> Option<&Outcome> {
        self.outcome.get()
    }
}

#[derive(Default)]
pub struct Session {
    /// What the dialog edits: the next run's settings, never the last one's.
    pub settings: Settings,
    /// The languages were chosen or used in this file. Until then it offers those of the last OCR.
    pub own_languages: bool,
    pub status: Status,
    /// The last admitted run, running or finished.
    pub run: Option<Arc<Run>>,
    /// The run an assistant request still waits for; its cancel means that one. Only the request
    /// holds it, so this ends with the request.
    pub awaited: Weak<Arc<Run>>,
    /// How long the pages of the run still take.
    pub estimate: Estimate,
    /// A stop was asked for and the run has not ended yet.
    pub stopping: bool,
    /// The run's outcome has not been shown in a dialog yet.
    pub unseen: bool,
    /// Bumped when a run ends, so dialogs read model states again.
    pub generation: u64,
    /// Doubtful pages removed by a reversible page operation, keyed by file checkpoint.
    deleted: Vec<(u64, Vec<LowConfidencePage>)>,
    /// The file command that owns the last OCR receipt, including while undone.
    pub applied_command: Option<u64>,
    /// Last known model states kept across dialog reopens so installed languages
    /// never flash as needing download while the background refresh runs.
    pub cached_states: Option<HashMap<&'static str, State>>,
}

impl Session {
    pub fn active(&self) -> bool {
        matches!(self.status, Status::Running(_) | Status::Applying)
    }

    /// Languages for a file that has none of its own yet: those of the last OCR in any file, else
    /// the language of the app.
    pub fn offer_languages(&mut self, cx: &App) {
        if self.own_languages || self.active() {
            return;
        }
        let active = &cx.global::<crate::shell::settings::Settings>().active;
        if !active.ocr_languages.is_empty() {
            self.settings.languages = active.ocr_languages.clone();
        } else if let Some(code) =
            registry::of_interface(crate::shell::catalog::LANGUAGES[active.strings.language].0)
        {
            self.settings.languages = vec![code];
        }
    }

    pub fn applying(&self) -> bool {
        self.status == Status::Applying
    }

    /// Stops a run before its result is committed; a committed result stays and says so.
    pub fn cancel(&mut self) {
        if self.active()
            && let Some(run) = &self.run
        {
            run.handle.cancel();
            self.stopping = true;
        }
    }

    /// Whether an assistant's cancel has a run to stop: the one its request waits
    /// for, or else whichever goes on.
    pub fn assistant_may_cancel(&self) -> bool {
        let ended = |run: Arc<Arc<Run>>| run.outcome().is_some();
        self.active() && !self.awaited.upgrade().is_some_and(ended)
    }

    /// Admits a run and shows it from its first phase.
    pub fn begin(&mut self, run: Arc<Run>) {
        self.run = Some(run);
        self.stopping = false;
        self.unseen = false;
        self.deleted.clear();
        self.applied_command = None;
        self.status = Status::Running(Phase::Preparing);
        self.estimate = Estimate::default();
    }

    /// Ends `run` on its receipt, and in the document's status unless a newer run has it.
    pub fn end(&mut self, run: &Arc<Run>, outcome: Outcome) {
        let _ = run.outcome.set(outcome.clone());
        if !self.run.as_ref().is_some_and(|last| Arc::ptr_eq(last, run)) {
            return;
        }
        self.unseen = true;
        self.deleted.clear();
        self.applied_command = None;
        self.status = Status::Finished(outcome);
        self.stopping = false;
        self.generation += 1;
    }

    /// Move the live review with the pages. The run's immutable receipt stays in original order.
    pub fn moved(&mut self, map: Option<&crate::history::pages::PageMap>, checkpoint: Option<u64>) {
        use crate::history::pages::Slot;
        let Status::Finished(Outcome::Applied { outline }) = &mut self.status else {
            return;
        };
        let Some(map) = map else {
            outline.low_confidence.clear();
            self.deleted.clear();
            return;
        };
        let restored = checkpoint.and_then(|key| {
            let index = self.deleted.iter().position(|(id, _)| *id == key)?;
            Some(self.deleted.remove(index).1)
        });
        if outline.low_confidence.is_empty() && restored.is_none() {
            return;
        }
        let inverse = map.invert();
        let mut removed = Vec::new();
        outline.low_confidence.retain_mut(|item| {
            if let Some(Slot::From(page)) = inverse.slots().get((item.page - 1) as usize) {
                item.page = page + 1;
                true
            } else {
                removed.push(*item);
                false
            }
        });
        if let Some(restored) = restored {
            outline.low_confidence.extend(restored);
        }
        outline.low_confidence.sort_by_key(|item| item.page);
        if let Some(key) = checkpoint
            && !removed.is_empty()
        {
            self.deleted.push((key, removed));
            if self.deleted.len() > super::review::DELETED_DRAFTS_KEPT {
                self.deleted.remove(0);
            }
        }
    }

    /// Clears a finished applied/nothing-to-do result and its tracking metadata.
    pub fn clear_finished(&mut self) {
        self.status = Status::Idle;
        self.unseen = false;
        self.deleted.clear();
        self.applied_command = None;
    }

    /// Undo hides the review. Redo of that exact command reopens the original receipt.
    pub fn revised(&mut self, edits: &crate::pilot_edit::PilotEdit) {
        let Some(key) = self.applied_command else {
            return;
        };
        match edits.command_applied(key) {
            Some(false) => {
                self.status = Status::Idle;
                self.unseen = false;
                self.deleted.clear();
            }
            Some(true) => {
                if self.status == Status::Idle
                    && let Some(outcome) = self.run.as_ref().and_then(|run| run.outcome())
                {
                    self.status = Status::Finished(outcome.clone());
                    self.unseen = true;
                }
            }
            None => {
                self.clear_finished();
                self.run = None;
            }
        }
    }

    /// Models whose download failed in the last run, for the picker's error state.
    pub fn failed_models(&self) -> Vec<&'static str> {
        match &self.status {
            Status::Finished(Outcome::Failed { code, .. }) => code
                .strip_prefix("model:")
                .and_then(|rest| rest.split(':').next())
                .and_then(registry::model)
                .map(|model| vec![model.code])
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }
}

/// Replaces `{name}` placeholders, as the TypeScript `t()` does.
pub fn fill(template: &str, values: &[(&str, String)]) -> String {
    values
        .iter()
        .fold(template.to_owned(), |text, (name, value)| {
            text.replace(&format!("{{{name}}}"), value)
        })
}

pub fn megabytes(bytes: u64, strings: &Strings) -> String {
    strings.format_fixed(bytes as f64 / 1_000_000.0, 1)
}

/// The progress line and percent of a running OCR.
pub fn progress(status: &Status, strings: &Strings) -> (String, Option<f32>) {
    let phase = match status {
        Status::Running(phase) => phase,
        Status::Applying => return (strings.text("ocr.progressStage.applying").to_owned(), None),
        _ => return (String::new(), None),
    };
    match phase {
        Phase::Preparing => (strings.text("ocr.preparing").to_owned(), None),
        Phase::Models(None) => (strings.text("ocr.progressStage.modelPrep").to_owned(), None),
        Phase::Models(Some(download)) => {
            let language = registry::model(download.model).map_or_else(
                || download.model.to_owned(),
                |m| strings.text(m.name_key).to_owned(),
            );
            let retry = fill(
                strings.text("ocr.modelDownload.retrying"),
                &[
                    ("language", language.clone()),
                    ("attempt", strings.format_uint(u64::from(download.attempt))),
                    (
                        "attempts",
                        strings.format_uint(u64::from(download.max_attempts)),
                    ),
                ],
            );
            if download.retrying {
                return (retry, None);
            }
            let percent = (100 * download.received)
                .checked_div(download.total)
                .unwrap_or(0)
                .min(100);
            let text = fill(
                strings.text("ocr.modelDownload.progress"),
                &[
                    ("language", language),
                    ("received", megabytes(download.received, strings)),
                    ("total", megabytes(download.total, strings)),
                    ("percent", strings.format_uint(percent)),
                ],
            );
            let text = if download.attempt > 1 {
                format!("{text} · {retry}")
            } else {
                text
            };
            (text, Some(percent as f32))
        }
        Phase::Processing { done, total } => (
            fill(
                strings.text("ocr.processingPages"),
                &[
                    ("processed", strings.format_uint(u64::from(*done))),
                    ("total", strings.format_uint(u64::from(*total))),
                ],
            ),
            Some(if *total == 0 {
                0.0
            } else {
                (*done as f32 * 100.0 / *total as f32).round()
            }),
        ),
        Phase::Validating => (
            strings.text("ocr.progressStage.indexing").to_owned(),
            Some(100.0),
        ),
    }
}

/// Summary line for an applied OCR run: pages that got text, pages that got none,
/// pages that kept existing text, how many pages may have OCR errors, and whether the result
/// is still unsaved.
pub fn summary(
    outline: &Outline,
    low_confidence: usize,
    unsaved: bool,
    strings: &Strings,
) -> Option<String> {
    let kept = outline.kept_pages();
    if outline.read == 0 && outline.textless == 0 && kept == 0 && low_confidence == 0 {
        return None;
    }
    let mut parts = Vec::new();
    if outline.read > 0 {
        parts.push(strings.count("ocr.result.withText", outline.read as usize));
    }
    if outline.textless > 0 {
        parts.push(strings.count("ocr.result.withoutText", outline.textless as usize));
    }
    if kept > 0 {
        let mut line = fill(
            strings.text("ocr.existingTextKept"),
            &[("count", strings.format_uint(kept as u64))],
        );
        if !line.ends_with(['.', '。', '!', '?']) {
            line.push('.');
        }
        parts.push(line);
    }
    if low_confidence > 0 {
        parts.push(strings.count("ocr.result.likelyWrongSummary", low_confidence));
    }
    if unsaved && outline.read > 0 {
        parts.push(strings.text("scanCleanup.notSavedYet").to_owned());
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// The outcome as the reader reads it: a title, whether it warns, and its detail lines.
pub fn outcome(
    outcome: &Outcome,
    low_confidence: usize,
    unsaved: bool,
    strings: &Strings,
) -> (String, bool, Vec<String>) {
    let diagnostic = |d: &super::run::Diagnostic| {
        d.key().map(|key| {
            fill(
                strings.text(key),
                &[("page", strings.format_uint(u64::from(d.page.unwrap_or(0))))],
            )
        })
    };
    match outcome {
        Outcome::Cancelled => (
            format!(
                "{} · {}",
                strings.text("ocr.runTitle"),
                strings.text("annotations.replyStatus.cancelled")
            ),
            false,
            Vec::new(),
        ),
        Outcome::Applied { outline } => {
            let alerts: Vec<String> = outline
                .errors
                .iter()
                .cloned()
                .chain(outline.warnings(true).filter_map(diagnostic))
                .collect();
            let warn = !alerts.is_empty();
            let mut lines = Vec::new();
            if let Some(line) = summary(outline, low_confidence, unsaved, strings) {
                lines.push(line);
            }
            lines.extend(alerts);
            lines.dedup();
            let title = if warn {
                "ocr.partialComplete"
            } else {
                "ocr.complete"
            };
            (strings.text(title).to_owned(), warn, lines)
        }
        Outcome::NothingToDo { outline } => {
            // `formatOcrNoPagesToProcessDescription`.
            let kept: Vec<_> = outline
                .diagnostics
                .iter()
                .filter(|d| d.info && d.code == "OCR_EXISTING_TEXT_SKIPPED")
                .collect();
            let count = outline.skipped.map_or_else(
                || {
                    if kept.is_empty() {
                        0
                    } else {
                        kept.len() + outline.omitted as usize
                    }
                },
                |count| count as usize,
            );
            let mut lines = Vec::new();
            match (count, kept.first()) {
                (1, Some(only)) if only.page.is_some() => lines.extend(diagnostic(only)),
                (0, _) => {}
                _ => lines.push(fill(
                    strings.text("ocr.existingTextKept"),
                    &[("count", strings.format_uint(count as u64))],
                )),
            }
            lines.extend(
                outline
                    .diagnostics
                    .iter()
                    .filter(|d| d.info && d.code != "OCR_EXISTING_TEXT_SKIPPED")
                    .filter_map(diagnostic),
            );
            lines.dedup();
            (
                strings.text("ocr.noPagesToProcess").to_owned(),
                false,
                lines,
            )
        }
        Outcome::Changed => (
            strings.text("errors.ocr.changedReload").to_owned(),
            true,
            Vec::new(),
        ),
        Outcome::Failed { code, outline } => {
            let mut lines: Vec<String> = outline.errors.clone();
            lines.extend(outline.warnings(false).filter_map(diagnostic));
            let title = if code.starts_with("model:") {
                lines.push(strings.text("ocr.languagePicker.retryDownload").to_owned());
                "errors.ocr.errorCode.modelDownloadFailed"
            } else if code == "start" {
                "errors.ocr.start"
            } else {
                "errors.ocr.createSearchablePdf"
            };
            lines.dedup();
            (strings.text(title).to_owned(), true, lines)
        }
    }
}

/// The profile's model store, one per process.
pub(crate) struct Shared(Models, u64);

impl Global for Shared {}

pub fn models(cx: &mut App) -> Models {
    if let Some(shared) = cx.try_global::<Shared>() {
        return shared.0.clone();
    }
    let profile: Option<PathBuf> = crate::workspace::session::profile(cx);
    let models = Models::new(super::models::default_dir(profile.as_deref()));
    cx.set_global(Shared(models.clone(), 0));
    models
}

/// Revision of the process-wide model inventory.
pub(crate) fn model_generation(cx: &App) -> u64 {
    cx.global::<Shared>().1
}

pub(crate) fn models_changed(cx: &mut App) {
    let _ = models(cx);
    cx.global_mut::<Shared>().1 += 1;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::run::LowConfidencePage;
    use crate::shell::catalog::{Strings, language};

    #[test]
    fn applied_outcome_reports_page_counts_unsaved_and_likely_wrong_pages() {
        let strings = Strings::new(language("en"));
        let outline = Outline {
            read: 4,
            textless: 1,
            low_confidence: vec![
                LowConfidencePage {
                    page: 2,
                    confidence: 45,
                },
                LowConfidencePage {
                    page: 4,
                    confidence: 62,
                },
            ],
            ..Outline::default()
        };
        let (title, warn, lines) = outcome(&Outcome::Applied { outline }, 2, true, &strings);
        assert_eq!(title, strings.text("ocr.complete"));
        assert!(!warn);
        assert_eq!(
            lines,
            vec![
                "4 pages got text. 1 page got none. 2 pages may have OCR errors. Not saved yet."
                    .to_owned()
            ]
        );

        let kept_outline = Outline {
            read: 2,
            diagnostics: vec![crate::ocr::run::Diagnostic {
                code: "OCR_EXISTING_TEXT_SKIPPED".into(),
                info: true,
                page: Some(1),
            }],
            ..Outline::default()
        };
        let (_, _, kept_lines) = outcome(
            &Outcome::Applied {
                outline: kept_outline,
            },
            0,
            true,
            &strings,
        );
        assert_eq!(
            kept_lines,
            vec![
                "2 pages got text. Pages that kept their existing text: 1. Not saved yet."
                    .to_owned()
            ]
        );

        let saved_outline = Outline {
            read: 1,
            textless: 0,
            ..Outline::default()
        };
        let (_, _, saved_lines) = outcome(
            &Outcome::Applied {
                outline: saved_outline,
            },
            0,
            false,
            &strings,
        );
        assert_eq!(saved_lines, vec!["1 page got text.".to_owned()]);

        let fr_strings = Strings::new(language("fr"));
        let textless_only = Outline {
            read: 0,
            textless: 2,
            ..Outline::default()
        };
        let (_, _, fr_lines) = outcome(
            &Outcome::Applied {
                outline: textless_only,
            },
            0,
            false,
            &fr_strings,
        );
        assert_eq!(fr_lines, vec!["2 pages n’ont reçu aucun texte.".to_owned()]);
    }
}

/// Each model's state, read off the interface thread.
pub fn states(models: &Models) -> std::collections::HashMap<&'static str, State> {
    registry::MODELS
        .iter()
        .map(|model| (model.code, models.state(model.code)))
        .collect()
}
