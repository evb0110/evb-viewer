//! A document's scan cleanup review (section 11.2 "lifetimes"): the reader's choices, their undo, and
//! the detection measured for them. It belongs to the shared document, so it outlives the workspace
//! that shows it and every view of the document sees the same review; closing the document's last
//! view stops its detection.
//!
//! Detection is asked for a pair, the bytes and the detection signature of the choices. Only the
//! detection asked for last may settle: one that finishes after the bytes or the choices moved on is
//! dropped, and its records are never shown or used. Detection never writes a choice, so a crop, a
//! cut or a turn the reader set stays as set whatever detection finishes later (SC06).
//!
//! The review's undo is its own while the workspace is open, as the text review's is (D28: Electron
//! records these edits in the document's ledger as the `scan-cleanup` source and resets them when the
//! workspace closes; nobody reaches an annotation's undo from the cleanup workspace).
use super::{
    job::{Basis, Records, Summary},
    preferences,
    settings::Options,
};
use crate::jobs::Stop;
use futures::channel::oneshot;
use std::sync::Arc;

/// Review edits kept for undo, as the text review keeps 100.
const UNDO_LIMIT: usize = 100;

/// A detection that runs.
pub struct Detecting {
    pub serial: u64,
    pub basis: Basis,
    pub detection: String,
    pub stop: Stop,
    pub done: u32,
    pub total: u32,
}

/// Why no records fit, when detection ended without them.
#[derive(Clone, Debug, PartialEq)]
pub enum Ended {
    /// The reader stopped it; it starts again only when asked.
    Stopped,
    Failed(String),
}

/// A cleanup that runs (`scan-convert` of every page, or of the chosen ones).
pub struct Running {
    pub serial: u64,
    pub stop: Stop,
    pub done: u32,
    pub total: u32,
}

/// How the last cleanup ended.
#[derive(Clone, Debug, PartialEq)]
pub enum RunEnd {
    /// Its output opened as a new document.
    Opened(Summary),
    Stopped,
    /// The interface key of why.
    Failed(&'static str),
}

/// The initiating view has first claim. Keep it weak so closing a view can still stop a run.
pub struct PendingOutput {
    pub source: gpui::WeakEntity<crate::viewport::Viewer>,
    pub document: gpui::Entity<crate::workspace::document::SharedDocument>,
}

/// Lifecycle of reading `<profile>/scan-cleanup-settings.json` for this document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoadState {
    #[default]
    Unloaded,
    Loading,
    Loaded,
    Failed,
}

#[derive(Default)]
pub struct Review {
    pub options: Options,
    undo: Vec<Options>,
    redo: Vec<Options>,
    /// The last finished detection. Read it through `current`.
    records: Option<Arc<Records>>,
    pub detecting: Option<Detecting>,
    /// How detection of `(basis, signature)` ended without records.
    ended: Option<(Basis, String, Ended)>,
    serial: u64,
    pub run: Option<Running>,
    pub ran: Option<RunEnd>,
    /// A finished cleanup's output, until a view of this document hands it to its window.
    pub output: Option<PendingOutput>,
    /// This document is a cleanup's output: what the run reported, until the reader dismisses it.
    pub made: Option<Summary>,
    /// Whether the saved choices have been read (or failed to read).
    pub load_state: LoadState,
    /// The key of this document's saved choices: the SHA-256 of the bytes they were read for.
    pub sha256: Option<String>,
    /// Bumped by each edit; only the newest schedules a debounced write of the saved choices.
    pub saves: u64,
    /// Monotonic edit generation awaiting persistence; compared with `prefs_saved`.
    pub prefs_dirty: u64,
    /// Highest `prefs_dirty` generation confirmed written to disk.
    pub prefs_saved: u64,
    /// Whether a background preference write is currently in flight.
    pub prefs_writing: bool,
    /// Number of consecutive automatic retries attempted for the current failed write.
    pub prefs_retries: u32,
    /// Waiters awaiting the pending preference write to settle (flush on close or shutdown).
    pub prefs_flushes: Vec<oneshot::Sender<bool>>,
}

impl Review {
    /// Changes the choices as one undoable edit. Returns whether anything changed.
    pub fn edit(&mut self, edit: impl FnOnce(&mut Options)) -> bool {
        let before = self.options.clone();
        edit(&mut self.options);
        if self.options == before {
            return false;
        }
        self.undo.push(before);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(before) = self.undo.pop() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.options, before));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(after) = self.redo.pop() else {
            return false;
        };
        self.undo.push(std::mem::replace(&mut self.options, after));
        true
    }

    /// The workspace closed: its edits stay, their undo goes.
    pub fn forget_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    /// Merges the stored choices that finished loading with any edits made meanwhile, and rebases
    /// the in-memory undo/redo snapshots so Undo returns to the loaded choices instead of defaults.
    pub fn apply_loaded(&mut self, loaded: Options) {
        self.options = preferences::merge_edits(&loaded, &self.options);
        for snapshot in &mut self.undo {
            *snapshot = preferences::merge_edits(&loaded, snapshot);
        }
        for snapshot in &mut self.redo {
            *snapshot = preferences::merge_edits(&loaded, snapshot);
        }
    }

    /// Whether there are edits that have not reached disk yet and the store loaded cleanly.
    pub fn has_pending_prefs(&self) -> bool {
        self.load_state == LoadState::Loaded && self.prefs_dirty > self.prefs_saved
    }

    pub fn settle_prefs_flushes(&mut self, written: bool) {
        for waiter in self.prefs_flushes.drain(..) {
            let _ = waiter.send(written);
        }
    }

    /// The records measured on the document's bytes of `generation` for the current choices, if any.
    pub fn current(&self, generation: u64) -> Option<&Arc<Records>> {
        self.records.as_ref().filter(|records| {
            records.basis.generation == generation
                && records.detection == self.options.detection_signature()
        })
    }

    /// How detection for `generation` and the current choices ended without records, if it did.
    pub fn ended(&self, generation: u64) -> Option<&Ended> {
        self.ended
            .as_ref()
            .filter(|(basis, signature, _)| {
                basis.generation == generation && *signature == self.options.detection_signature()
            })
            .map(|(_, _, ended)| ended)
    }

    /// Whether detection should start for `generation`: no records fit, none runs for it, and it did
    /// not end for it already. A detection for anything else is stopped by `begin`.
    pub fn wants_detection(&self, generation: u64) -> bool {
        let signature = self.options.detection_signature();
        self.current(generation).is_none()
            && self.ended(generation).is_none()
            && !self
                .detecting
                .as_ref()
                .is_some_and(|d| d.basis.generation == generation && d.detection == signature)
    }

    /// Starts tracking a detection of `basis` for the current choices; a running one is stopped.
    pub fn begin(&mut self, basis: Basis, total: u32) -> &Detecting {
        self.stop();
        self.serial += 1;
        self.ended = None;
        self.detecting.insert(Detecting {
            serial: self.serial,
            basis,
            detection: self.options.detection_signature(),
            stop: Stop::default(),
            done: 0,
            total,
        })
    }

    /// Progress of detection `serial`; another one's is ignored.
    pub fn progress(&mut self, serial: u64, done: u32, total: u32) -> bool {
        match &mut self.detecting {
            Some(d) if d.serial == serial => {
                (d.done, d.total) = (done, total);
                true
            }
            _ => false,
        }
    }

    /// Detection `serial` ended. Only the one running now settles; an earlier one's result is dropped.
    pub fn settle(&mut self, serial: u64, result: Result<Records, Ended>) -> bool {
        if self.detecting.as_ref().is_none_or(|d| d.serial != serial) {
            return false;
        }
        let detecting = self.detecting.take().expect("checked above");
        match result {
            Ok(records) => self.records = Some(Arc::new(records)),
            Err(ended) => self.ended = Some((detecting.basis, detecting.detection, ended)),
        }
        true
    }

    /// Stops the running detection. It settles as stopped, so it waits to be asked again.
    pub fn stop(&mut self) {
        if let Some(d) = &self.detecting {
            d.stop.stop();
        }
    }

    /// Stops detection and any cleanup: the document's last view closed.
    pub fn stop_all(&mut self) {
        self.stop();
        self.stop_run();
    }

    /// Starts tracking a cleanup of `total` pages; it needs the records of the current choices.
    pub fn begin_run(&mut self, total: u32) -> &Running {
        self.serial += 1;
        self.ran = None;
        self.run.insert(Running {
            serial: self.serial,
            stop: Stop::default(),
            done: 0,
            total,
        })
    }

    pub fn run_progress(&mut self, serial: u64, done: u32, total: u32) -> bool {
        match &mut self.run {
            Some(run) if run.serial == serial => {
                (run.done, run.total) = (done, total);
                true
            }
            _ => false,
        }
    }

    /// Cleanup `serial` ended; only the one running settles.
    pub fn end_run(&mut self, serial: u64, end: RunEnd) -> bool {
        if self.run.as_ref().is_none_or(|run| run.serial != serial) {
            return false;
        }
        self.run = None;
        self.ran = Some(end);
        true
    }

    pub fn stop_run(&mut self) {
        if let Some(run) = &self.run {
            run.stop.stop();
        }
    }

    /// Asks detection to run again for the current choices after it was stopped or failed.
    pub fn retry(&mut self) {
        self.ended = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::settings::{LayoutMode, Rect};
    use std::path::PathBuf;

    fn basis(generation: u64) -> Basis {
        Basis {
            input: PathBuf::from("/home/example/scan.pdf"),
            generation,
        }
    }

    #[test]
    fn edits_undo_and_redo_and_a_no_op_is_no_edit() {
        let mut review = Review::default();
        assert!(!review.edit(|options| options.crop = true));
        assert!(review.edit(|options| options.crop = false));
        assert!(review.edit(|options| options.layout_mode = LayoutMode::ForceSingle));
        assert!(review.undo());
        assert_eq!(review.options.layout_mode, LayoutMode::Auto);
        assert!(!review.options.crop);
        assert!(review.redo());
        assert_eq!(review.options.layout_mode, LayoutMode::ForceSingle);
        assert!(review.undo() && review.undo() && !review.undo());
        assert_eq!(review.options, Options::default());
        review.edit(|options| options.thickness = 2);
        assert!(!review.can_redo(), "a new edit drops the redo");
        review.forget_history();
        assert!(!review.can_undo());
        assert_eq!(review.options.thickness, 2, "closing keeps the choices");
    }

    #[test]
    fn a_detection_asked_for_earlier_never_settles() {
        let mut review = Review::default();
        assert!(review.wants_detection(0));
        let first = review.begin(basis(0), 3).serial;
        let first_stop = review.detecting.as_ref().unwrap().stop.clone();
        assert!(!review.wants_detection(0), "one runs for it");
        review.edit(|options| options.layout_mode = LayoutMode::ForceTwoPage);
        assert!(review.wants_detection(0), "the choices moved on");
        let second = review.begin(basis(0), 3).serial;
        assert!(first_stop.stopped(), "the stale one is stopped");
        assert!(!review.progress(first, 1, 3));
        assert!(
            !review.settle(first, Err(Ended::Failed("late".into()))),
            "a stale end is dropped"
        );
        assert!(review.detecting.is_some());
        assert!(review.settle(second, Err(Ended::Stopped)));
        assert_eq!(review.ended(0), Some(&Ended::Stopped));
        assert!(!review.wants_detection(0), "a stop waits to be asked");
        assert!(review.wants_detection(1), "other bytes are measured again");
        review.retry();
        assert!(review.wants_detection(0));
    }

    #[test]
    fn a_crop_is_no_reason_to_measure_again() {
        let mut review = Review::default();
        review.begin(basis(0), 1);
        review.edit(|options| {
            options.edit_page(1, |page| {
                page.manual_content_boxes.full = Some(Rect {
                    rotation_degrees: 0,
                    x_normalized: 0.1,
                    y_normalized: 0.1,
                    width_normalized: 0.5,
                    height_normalized: 0.5,
                })
            })
        });
        assert!(!review.wants_detection(0));
    }
}
