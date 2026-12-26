//! A document's OCR: its chosen settings and its one run, which every view of the document shows
//! and none of them owns (Electron's "The document's OCR run: views show it, none of them owns it").
use super::{
    chooser::{Pages, Settings},
    models::{Models, State},
    registry,
    run::{Handle, Outline, Phase},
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
    /// The file on disk could not be confirmed as the one we opened and read.
    FileChanged,
    /// The validated searchable PDF is kept in job scratch because the app store refused it for a
    /// storage reason.
    Kept {
        folder: PathBuf,
        size_bytes: Option<u64>,
        uncertain: bool,
        outline: Outline,
    },
    Failed {
        code: String,
        outline: Outline,
    },
}

/// A finished, validated OCR PDF kept in its existing `Candidate` scratch holder after an
/// app-store storage refusal.
pub struct KeptOcr {
    pub candidate: super::run::Candidate,
    pub basis: Arc<crate::pilot_edit::OcrBasis>,
    pub outline: Outline,
    pub revision: String,
    pub generation: u64,
    pub bytes_version: u64,
    pub protected: bool,
}

/// One unresolved result per run. A stopped reader can have finished pages in
/// its workspace before the writer produces a checked PDF. Once available, the
/// PDF takes precedence for retry, including an uncertain manifest replacement.
pub struct Pending {
    pub run: Arc<Run>,
    pub checked: Option<Arc<KeptOcr>>,
    /// A changed view must not turn an unknown commit into an ordinary discard.
    pub uncertain: bool,
    pub discard: Discard,
}

/// Only a read can be abandoned. Once accepted, settlement has the same
/// close barrier as any other commit.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Discard {
    NotAsked,
    Checking,
    Unresolved,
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
    /// Last known model states kept across dialog reopens so installed languages
    /// never flash as needing download while the background refresh runs.
    pub cached_states: Option<HashMap<&'static str, State>>,
    pub pending: Option<Pending>,
}

impl Session {
    pub fn active(&self) -> bool {
        matches!(self.status, Status::Running(_) | Status::Applying)
    }

    pub fn has_kept(&self) -> bool {
        self.pending.is_some()
    }

    pub fn checking_discard(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.discard == Discard::Checking)
    }

    /// Called only after the last close, Quit or restart is irrevocable.
    pub fn abandon_check(&mut self) {
        if self.checking_discard() {
            self.pending = None;
            self.run = None;
            self.status = Status::Idle;
        }
    }

    /// Consent to stop the reader cannot also discard its finished pages.
    /// Retry and the transition to a checked PDF keep the same decision.
    pub fn pending_job(&self) -> Option<u64> {
        self.pending
            .as_ref()
            .map(|pending| (1_u64 << 63) | pending.run.handle.job.run())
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
            && !self.has_kept()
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
        self.active() && !self.has_kept() && !self.awaited.upgrade().is_some_and(ended)
    }

    /// Admits a run and shows it from its first phase.
    pub fn begin(&mut self, run: Arc<Run>) {
        self.run = Some(run);
        self.stopping = false;
        self.unseen = false;
        self.status = Status::Running(Phase::Preparing);
        self.estimate = Estimate::default();
    }

    /// Keep the result until adoption or explicit discard. A late completion
    /// cannot replace a newer run or downgrade an already checked result.
    pub fn hold_kept(&mut self, run: &Arc<Run>, checked: Option<Arc<KeptOcr>>, outcome: Outcome) {
        if !self
            .run
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, run))
        {
            return;
        }
        let pending = self.pending.get_or_insert_with(|| Pending {
            run: run.clone(),
            checked: None,
            uncertain: false,
            discard: Discard::NotAsked,
        });
        if let Outcome::Kept { uncertain, .. } = &outcome {
            pending.uncertain = *uncertain;
            pending.discard = Discard::NotAsked;
        }
        if checked.is_some() {
            pending.checked = checked;
        }
        self.unseen = true;
        self.status = Status::Finished(outcome);
        self.stopping = false;
        self.generation += 1;
    }

    /// Ends `run` on its receipt, and in the document's status unless a newer run has it.
    pub fn end(&mut self, run: &Arc<Run>, outcome: Outcome) {
        let _ = run.outcome.set(outcome.clone());
        if !self.run.as_ref().is_some_and(|last| Arc::ptr_eq(last, run)) {
            return;
        }
        self.unseen = true;
        self.status = Status::Finished(outcome);
        self.stopping = false;
        self.generation += 1;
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

/// The outcome as the reader reads it: a title, whether it warns, and its detail lines.
pub fn outcome(outcome: &Outcome, strings: &Strings) -> (String, bool, Vec<String>) {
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
            let mut lines: Vec<String> = outline
                .errors
                .iter()
                .cloned()
                .chain(outline.warnings(true).filter_map(diagnostic))
                .collect();
            let warn = !lines.is_empty();
            let kept = outline.kept_pages();
            if kept > 0 {
                lines.push(fill(
                    strings.text("ocr.existingTextKept"),
                    &[("count", strings.format_uint(kept as u64))],
                ));
            }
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
            let count = if kept.is_empty() {
                0
            } else {
                kept.len() + outline.omitted as usize
            };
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
            strings.text("errors.ocr.documentChanged").to_owned(),
            true,
            Vec::new(),
        ),
        Outcome::FileChanged => (
            strings.text("errors.ocr.fileChanged").to_owned(),
            true,
            Vec::new(),
        ),
        Outcome::Kept {
            folder,
            size_bytes,
            uncertain,
            ..
        } => {
            let mut lines = vec![strings.finished_pdf(folder, *size_bytes)];
            if *uncertain {
                lines.push(strings.text("ocr.keptUncertain").to_owned());
            }
            (strings.text("ocr.keptTitle").to_owned(), true, lines)
        }
        Outcome::Failed { code, outline } => {
            let mut lines: Vec<String> = outline.errors.clone();
            lines.extend(outline.warnings(false).filter_map(diagnostic));
            let title = if code.starts_with("model:") && code.ends_with(":DISK_FULL") {
                "errors.disk.appFull"
            } else if code.starts_with("model:") {
                lines.push(strings.text("ocr.languagePicker.retryDownload").to_owned());
                "errors.ocr.errorCode.modelDownloadFailed"
            } else if code == "adopt:app-disk-full" {
                "errors.disk.appFull"
            } else if code == "temporary-disk-full" {
                "errors.disk.temporaryFull"
            } else if code == "disk-full" {
                "errors.disk.full"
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

/// Each model's state, read off the interface thread.
pub fn states(models: &Models) -> std::collections::HashMap<&'static str, State> {
    registry::MODELS
        .iter()
        .map(|model| (model.code, models.state(model.code)))
        .collect()
}

#[test]
fn an_unconfirmed_file_suggests_reloading_and_first_protects_edits() {
    let strings = Strings::default();
    let (local, warning, _) = outcome(&Outcome::Changed, &strings);
    assert!(warning && local.contains("Run OCR again"));
    assert!(!local.to_lowercase().contains("reload"));
    let (external, warning, _) = outcome(&Outcome::FileChanged, &strings);
    assert!(warning && external.contains("could not confirm") && external.contains("on disk"));
    assert!(!external.contains("during OCR"));
    assert!(external.find("Save As").unwrap() < external.find("reload").unwrap());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_outcome_distinguishes_app_and_temporary_disk_full_from_network_errors() {
        let strings = Strings::default();
        let (title, failed, lines) = outcome(
            &Outcome::Failed {
                code: "model:eng:DISK_FULL".into(),
                outline: Default::default(),
            },
            &strings,
        );
        assert!(failed);
        assert_eq!(title, strings.text("errors.disk.appFull"));
        assert!(
            !lines
                .iter()
                .any(|line| line == strings.text("ocr.languagePicker.retryDownload")),
            "disk-full model refusal must not blame network or show retry-download hint"
        );

        let (adopt, _, _) = outcome(
            &Outcome::Failed {
                code: "adopt:app-disk-full".into(),
                outline: Default::default(),
            },
            &strings,
        );
        assert_eq!(adopt, strings.text("errors.disk.appFull"));

        let (temp, _, _) = outcome(
            &Outcome::Failed {
                code: "temporary-disk-full".into(),
                outline: Default::default(),
            },
            &strings,
        );
        assert_eq!(temp, strings.text("errors.disk.temporaryFull"));

        let (neutral, _, _) = outcome(
            &Outcome::Failed {
                code: "disk-full".into(),
                outline: Default::default(),
            },
            &strings,
        );
        assert_eq!(neutral, strings.text("errors.disk.full"));

        let (net, _, net_lines) = outcome(
            &Outcome::Failed {
                code: "model:eng:NETWORK_UNREACHABLE".into(),
                outline: Default::default(),
            },
            &strings,
        );
        assert_eq!(
            net,
            strings.text("errors.ocr.errorCode.modelDownloadFailed")
        );
        assert!(
            net_lines
                .iter()
                .any(|line| line == strings.text("ocr.languagePicker.retryDownload"))
        );
    }
}
