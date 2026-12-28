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
    Failed {
        code: String,
        outline: Outline,
    },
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
    pub(crate) adoption: OnceLock<crate::jobs::files::Cancel>,
    outcome: OnceLock<Outcome>,
}

impl Run {
    pub fn new(settings: Settings, pages: Pages, handle: Handle) -> Arc<Self> {
        Arc::new(Self {
            settings,
            pages,
            commit: Commit::default(),
            handle,
            adoption: OnceLock::new(),
            outcome: OnceLock::new(),
        })
    }

    /// How this run ended, or none while it goes on.
    pub fn outcome(&self) -> Option<&Outcome> {
        self.outcome.get()
    }
}

#[derive(Default, PartialEq)]
pub enum Origin {
    #[default]
    Default,
    Manual,
    Accepted,
    Suggested(Vec<&'static str>),
    Proposal(&'static str),
    Uncertain,
}

/// Dialogs hold the request alive. A linked editor or Start can retire it immediately.
pub type Request = Arc<std::sync::atomic::AtomicBool>;

#[derive(Default)]
pub struct Session {
    /// What the dialog edits: the next run's settings, never the last one's.
    pub settings: Settings,
    pub origin: Origin,
    pub sample: Option<[u32; 2]>,
    pub pending: Weak<std::sync::atomic::AtomicBool>,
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
    pub saving: Option<u32>,
    /// The run's outcome has not been shown in a dialog yet.
    pub unseen: bool,
    /// Bumped when a run ends, so dialogs read model states again.
    pub generation: u64,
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
        if self.origin != Origin::Default || self.active() {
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

    pub fn stop_suggesting(&mut self) {
        if let Some(active) = std::mem::take(&mut self.pending).upgrade() {
            active.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn manual(&mut self) {
        self.stop_suggesting();
        self.origin = Origin::Manual;
    }

    pub fn revised(&mut self) {
        self.sample = None;
        self.stop_suggesting();
        if let Origin::Suggested(previous) = &mut self.origin {
            self.settings.languages = std::mem::take(previous);
        }
        if !matches!(self.origin, Origin::Manual | Origin::Accepted) {
            self.origin = Origin::Default;
        }
    }

    pub fn accept(
        &mut self,
        request: &Weak<std::sync::atomic::AtomicBool>,
        report: &serde_json::Value,
    ) {
        if !self.pending.ptr_eq(request) || request.strong_count() == 0 {
            return;
        }
        self.stop_suggesting();
        if let Some(language) = report["Scan"].as_str().and_then(registry::language) {
            self.origin = Origin::Proposal(language.code);
        } else if let Some(language) = report["Suggested"].as_str().and_then(registry::language) {
            if self.settings.languages.len() != 1 {
                self.origin = Origin::Proposal(language.code);
                return;
            }
            self.origin = Origin::Suggested(std::mem::replace(
                &mut self.settings.languages,
                vec![language.code],
            ));
        } else if report == "Uncertain" {
            self.origin = Origin::Uncertain;
        }
    }

    pub fn description(&self, strings: &Strings) -> Option<String> {
        matches!(self.origin, Origin::Suggested(_)).then(|| {
            strings
                .text("ocr.languagePicker.suggestionDetail")
                .to_owned()
        })
    }

    pub fn summary(&self, strings: &Strings) -> String {
        let language = self.settings.summary(strings);
        let key = match self.origin {
            Origin::Suggested(_) => "ocr.languagePicker.suggested",
            Origin::Uncertain => "ocr.languagePicker.uncertain",
            _ => return language,
        };
        fill(strings.text(key), &[("language", language)])
    }

    pub fn applying(&self) -> bool {
        self.saving.is_some() || self.status == Status::Applying
    }

    pub fn can_keep(&self) -> Option<u32> {
        let n = self
            .run
            .as_ref()?
            .handle
            .recognized
            .load(std::sync::atomic::Ordering::Relaxed);
        (n > 0
            && !self.stopping
            && !self.applying()
            && matches!(self.status, Status::Running(Phase::Processing { .. })))
        .then_some(n)
    }

    pub fn keep(&mut self) {
        if let Some(n) = self.can_keep()
            && let Some(run) = &self.run
        {
            self.saving = Some(n);
            self.status = Status::Applying;
            run.handle.job.keep_ocr();
        }
    }

    pub fn progress(&self, strings: &Strings) -> (String, Option<f32>) {
        if let (Some(n), Status::Applying) = (self.saving, &self.status) {
            return (
                fill(
                    strings.text("ocr.savingPages"),
                    &[("count", strings.format_uint(n.into()))],
                ),
                None,
            );
        }
        progress(&self.status, strings)
    }

    /// Stops a run before its result is committed; a committed result stays and says so.
    pub fn cancel(&mut self) {
        if self.active()
            && self.saving.is_none()
            && let Some(run) = &self.run
        {
            run.handle.cancel();
            if let Some(queued) = run.adoption.get() {
                queued.cancel();
            }
            self.stopping = true;
        }
    }

    /// Whether an assistant's cancel has a run to stop: the one its request waits
    /// for, or else whichever goes on.
    pub fn assistant_may_cancel(&self) -> bool {
        let ended = |run: Arc<Arc<Run>>| run.outcome().is_some();
        self.active() && self.saving.is_none() && !self.awaited.upgrade().is_some_and(ended)
    }

    /// Admits a run and shows it from its first phase.
    pub fn begin(&mut self, run: Arc<Run>) {
        self.stop_suggesting();
        self.origin = if matches!(self.origin, Origin::Suggested(_) | Origin::Accepted) {
            Origin::Accepted
        } else {
            Origin::Manual
        };
        self.run = Some(run);
        self.stopping = false;
        self.saving = None;
        self.unseen = false;
        self.status = Status::Running(Phase::Preparing);
        self.estimate = Estimate::default();
    }

    pub fn owns(&self, run: &Arc<Run>) -> bool {
        self.run.as_ref().is_some_and(|last| Arc::ptr_eq(last, run))
    }

    /// Ends `run` on its receipt, and in the document's status unless a newer run has it.
    pub fn end(&mut self, run: &Arc<Run>, outcome: Outcome) {
        let _ = run.outcome.set(outcome.clone());
        if !self.owns(run) {
            return;
        }
        self.unseen = true;
        self.status = Status::Finished(outcome);
        self.stopping = false;
        self.saving = None;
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
        Phase::FinishPicture => (
            strings.text("errors.annotation.finishPicture").to_owned(),
            None,
        ),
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

const MAX_NO_TEXT_PAGE_RUNS: usize = 6;

fn format_page_ranges(pages: &[u32], limit: usize, strings: &Strings) -> (String, usize) {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &page in pages {
        match runs.last_mut() {
            Some((_, end)) if page == end.saturating_add(1) => *end = page,
            Some((_, end)) if page <= *end => {}
            _ => runs.push((page, page)),
        }
    }
    let visible = runs.len().min(limit);
    let formatted = runs[..visible]
        .iter()
        .map(|&(start, end)| {
            if start == end {
                strings.format_uint(u64::from(start))
            } else {
                format!(
                    "{}\u{2013}{}",
                    strings.format_uint(u64::from(start)),
                    strings.format_uint(u64::from(end))
                )
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let shown: usize = runs[..visible]
        .iter()
        .map(|&(start, end)| (end - start) as usize + 1)
        .sum();
    (format!("\u{2068}{formatted}\u{2069}"), shown)
}

fn no_text_line(pages: &[u32], total: usize, strings: &Strings) -> Option<String> {
    if total == 0 {
        return None;
    }
    if total == 1
        && let [only] = pages
    {
        return Some(fill(
            strings.text("ocr.noTextPagesOne"),
            &[("page", strings.format_uint(u64::from(*only)))],
        ));
    }
    if pages.is_empty() {
        return Some(fill(
            strings.text("ocr.noTextPagesCount"),
            &[("count", strings.format_uint(total as u64))],
        ));
    }
    let (listed, shown) = format_page_ranges(pages, MAX_NO_TEXT_PAGE_RUNS, strings);
    let more = total.saturating_sub(shown);
    if more == 0 {
        Some(fill(
            strings.text("ocr.noTextPagesMany"),
            &[
                ("count", strings.format_uint(total as u64)),
                ("pages", listed),
            ],
        ))
    } else {
        Some(fill(
            strings.text("ocr.noTextPagesMore"),
            &[
                ("count", strings.format_uint(total as u64)),
                ("pages", listed),
                ("more", strings.format_uint(more as u64)),
            ],
        ))
    }
}

impl Outcome {
    pub fn empty_detail(&self, strings: &Strings) -> Option<String> {
        let pages: Vec<_> = self.empty_pages().into_iter().collect();
        (!pages.is_empty()).then(|| {
            fill(
                strings.text("ocr.emptyPages"),
                &[("pages", format_page_ranges(&pages, usize::MAX, strings).0)],
            )
        })
    }

    pub fn empty_pages(&self) -> std::collections::BTreeSet<u32> {
        let Self::Applied { outline } = self else {
            return Default::default();
        };
        outline
            .diagnostics
            .iter()
            .filter(|d| d.info && d.code == "OCR_NO_TEXT_RECOGNIZED")
            .filter_map(|d| d.page.filter(|p| *p > 0))
            .collect()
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
    let is_no_text = |d: &&super::run::Diagnostic| d.code == "OCR_NO_TEXT_RECOGNIZED";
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
            let empty = outcome.empty_pages();
            let mut no_text = outline.no_text_pages();
            no_text.retain(|page| !empty.contains(page));
            let mut lines: Vec<String> = outline
                .errors
                .iter()
                .cloned()
                .chain(
                    outline
                        .warnings()
                        .filter(|d| !is_no_text(d))
                        .filter_map(diagnostic),
                )
                .collect();
            let warn = !lines.is_empty();
            if let Some(line) =
                no_text_line(&no_text, outline.no_text_total() - empty.len(), strings)
            {
                lines.push(line);
            }
            let kept = outline.kept_pages();
            if kept > 0 {
                lines.push(fill(
                    strings.text("ocr.existingTextKept"),
                    &[("count", strings.format_uint(kept as u64))],
                ));
            }
            let unreadable = outline.count("unreadable");
            if unreadable > 0 {
                lines.push(fill(
                    strings.text("ocr.unreadableCount"),
                    &[("count", strings.format_uint(unreadable as u64))],
                ));
            }
            lines.dedup();
            if !outline.pages.is_empty() {
                let mut title = fill(
                    strings.text("ocr.addedCount"),
                    &[("count", strings.format_uint(outline.count("added") as u64))],
                );
                let left = outline.count("untouched");
                if left > 0 {
                    title.push(' ');
                    title.push_str(&fill(
                        strings.text("ocr.notRead"),
                        &[("count", strings.format_uint(left as u64))],
                    ));
                }
                return (title, warn || unreadable > 0, lines);
            }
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
            let count = if outline.kept_count > 0 {
                outline.kept_count as usize
            } else if kept.is_empty() {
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
        Outcome::Failed { code, outline } => {
            let no_text = outline.no_text_pages();
            let mut lines: Vec<String> = outline.errors.clone();
            lines.extend(
                outline
                    .warnings()
                    .filter(|d| !is_no_text(d))
                    .filter_map(diagnostic),
            );
            if let Some(line) = no_text_line(&no_text, outline.no_text_total(), strings) {
                lines.push(line);
            }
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
    fn keep_holds_quit_like_adoption_until_the_result_is_known() {
        let mut session = Session::default();
        let handle = Handle::default();
        let run = Run::new(
            Settings::default(),
            Pages::All { count: 200 },
            handle.clone(),
        );
        session.begin(run.clone());
        session.status = Status::Running(Phase::Processing {
            done: 42,
            total: 200,
        });
        assert!(session.can_keep().is_none());
        handle
            .recognized
            .store(42, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(session.can_keep(), Some(42));
        session.keep();
        session.cancel();
        assert!(!handle.cancelled() && session.can_keep().is_none() && session.applying());
        let strings = Strings::default();
        assert_eq!(
            session.progress(&strings).0,
            "42 pages recognized. Saving the result…"
        );
        let outline = Outline {
            pages: (1..=200)
                .map(|n| (n, String::from(if n <= 42 { "added" } else { "untouched" })))
                .collect(),
            ..Default::default()
        };
        session.end(&run, Outcome::Applied { outline });
        assert!(!session.applying());
        assert_eq!(
            outcome(run.outcome().unwrap(), &strings).0,
            "Text added to 42 pages. 158 not read yet."
        );
    }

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

    #[test]
    fn applied_outcome_names_no_text_pages_calmly_once_without_alarm() {
        let strings = Strings::default();
        let no_text_diag = |page: u32| super::super::run::Diagnostic {
            code: "OCR_NO_TEXT_RECOGNIZED".into(),
            info: false,
            page: Some(page),
        };

        let mixed = super::super::run::Outline {
            diagnostics: vec![
                super::super::run::Diagnostic {
                    info: true,
                    ..no_text_diag(5)
                },
                no_text_diag(12),
                super::super::run::Diagnostic {
                    info: true,
                    ..no_text_diag(251)
                },
            ],
            ..Default::default()
        };
        let mixed = Outcome::Applied { outline: mixed };
        assert_eq!(outcome(&mixed, &strings).2, ["No text found on page 12."]);
        assert_eq!(
            mixed.empty_detail(&strings).unwrap(),
            "Empty pages: \u{2068}5, 251\u{2069}"
        );
        let capped = Outcome::Applied {
            outline: Outline {
                diagnostics: vec![super::super::run::Diagnostic {
                    info: true,
                    ..no_text_diag(5)
                }],
                no_text_count: 10_003,
                omitted: 10_002,
                ..Default::default()
            },
        };
        assert_eq!(
            outcome(&capped, &strings).2,
            ["Pages without recognized text: 10,002"]
        );
        assert_eq!(
            capped.empty_detail(&strings).unwrap(),
            "Empty pages: \u{2068}5\u{2069}"
        );

        // Single page without recognized text: calm success tone (warn == false), names page 4,
        // placed ahead of existingTextKept so the completion toast always shows it.
        let one = super::super::run::Outline {
            diagnostics: vec![
                super::super::run::Diagnostic {
                    code: "OCR_EXISTING_TEXT_SKIPPED".into(),
                    info: true,
                    page: Some(1),
                },
                no_text_diag(4),
            ],
            ..Default::default()
        };
        let (title, warn, lines) = outcome(&Outcome::Applied { outline: one }, &strings);
        assert_eq!(title, strings.text("ocr.complete"));
        assert!(!warn, "missing-text pages alone must not raise an alarm");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "No text found on page 4.");

        // Multiple pages collapse into one calm grouped line with total count and ranges.
        let ranges = super::super::run::Outline {
            diagnostics: [9, 4, 2, 6, 5, 4].into_iter().map(no_text_diag).collect(),
            ..Default::default()
        };
        let (_, warn, lines) = outcome(&Outcome::Applied { outline: ranges }, &strings);
        assert!(!warn);
        assert_eq!(
            lines,
            vec!["No text found on 5 pages: \u{2068}2, 4\u{2013}6, 9\u{2069}."]
        );

        // Many disjoint ranges cap cleanly and report total count and remaining page count.
        let many = super::super::run::Outline {
            diagnostics: [2, 4, 6, 8, 10, 12, 14, 15, 18]
                .into_iter()
                .map(no_text_diag)
                .collect(),
            ..Default::default()
        };
        let (_, warn, lines) = outcome(&Outcome::Applied { outline: many }, &strings);
        assert!(!warn);
        assert_eq!(
            lines,
            vec!["No text found on 9 pages: \u{2068}2, 4, 6, 8, 10, 12\u{2069}, and 3 more."]
        );

        // Capped diagnostics: engine counted 12 pages without text, only page 2 fit in diagnostics.
        let partially_capped = super::super::run::Outline {
            diagnostics: vec![no_text_diag(2)],
            no_text_count: 12,
            ..Default::default()
        };
        let (_, warn, lines) = outcome(
            &Outcome::Applied {
                outline: partially_capped,
            },
            &strings,
        );
        assert!(!warn);
        assert_eq!(
            lines,
            vec!["No text found on 12 pages: \u{2068}2\u{2069}, and 11 more."]
        );

        // Fully capped diagnostics: engine counted 12 pages without text, none fit in diagnostics.
        let fully_capped = super::super::run::Outline {
            no_text_count: 12,
            ..Default::default()
        };
        let (_, warn, lines) = outcome(
            &Outcome::Applied {
                outline: fully_capped,
            },
            &strings,
        );
        assert!(!warn);
        assert_eq!(lines, vec!["Pages without recognized text: 12"]);

        // When combined with a real error, warn stays true and no-text pages are still named.
        let with_error = super::super::run::Outline {
            errors: vec!["Page 3 failed".into()],
            diagnostics: vec![no_text_diag(7)],
            ..Default::default()
        };
        let (title, warn, lines) = outcome(
            &Outcome::Applied {
                outline: with_error,
            },
            &strings,
        );
        assert_eq!(title, strings.text("ocr.partialComplete"));
        assert!(warn);
        assert_eq!(lines, vec!["Page 3 failed", "No text found on page 7."]);

        // Every shipped language provides plain-word strings with all placeholders filled.
        for code in ["en", "de", "es", "fr", "it", "nl", "pt", "pt-BR", "ru"] {
            let loc = Strings::new(crate::shell::catalog::language(code));
            let l1 = no_text_line(&[3], 1, &loc).unwrap();
            let l2 = no_text_line(&[2, 4, 5], 3, &loc).unwrap();
            let l3 = no_text_line(&[2, 4, 6, 8, 10, 12, 14, 15], 8, &loc).unwrap();
            let l4 = no_text_line(&[], 12, &loc).unwrap();
            for line in [&l1, &l2, &l3, &l4] {
                assert!(!line.is_empty(), "{code}");
                assert!(
                    !line.contains('{') && !line.contains('}'),
                    "unresolved placeholder in {code}: {line}"
                );
            }
        }
    }
}
