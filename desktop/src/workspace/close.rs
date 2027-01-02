//! Closing is a decision about a particular set of edits. Keep confirmations
//! separate from the documents until every affected view agrees to close.
use crate::pilot_edit::NoteDraft;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Tab,
    Window,
    Quit,
    UpdateRestart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Ready,
    Prompted,
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum JobKind {
    Ocr,
    Cleanup,
    Export,
    Print,
    Optimize,
    Combine,
}

/// One run of a long job. A later run is another decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Job {
    /// Shared document key, or 0 for a job of one view, which its run alone names.
    pub document: u64,
    pub kind: JobKind,
    pub run: u64,
}

#[derive(Clone, Default)]
pub struct Changes {
    /// Shared document key and edit generation, independent of its views.
    pub document: Option<(u64, u64)>,
    /// Unapplied corrections are independent of edits a PDF Save can write.
    pub review: Option<(u64, u64)>,
    /// Document and preference generation of cleanup choices a write could not keep.
    pub scan: Option<(u64, u64)>,
    /// A composition belongs to one tab, even in a linked document.
    pub notes: Vec<(String, NoteDraft)>,
    /// The jobs that closing would stop.
    pub jobs: Vec<Job>,
    /// A finished, unsaved Optimize copy that closing would discard.
    pub optimize: Option<Job>,
    /// Unapplied page-numbering choices in one tab that closing would discard.
    pub numbering: Option<(String, crate::viewport::Numbering)>,
}

impl Changes {
    /// Save cannot preserve a job, an optimized copy, page-number drafts, or cleanup preferences.
    pub fn without_save(&self) -> bool {
        (self.review.is_some()
            || self.scan.is_some()
            || !self.jobs.is_empty()
            || self.optimize.is_some()
            || self.numbering.is_some())
            && self.document.is_none()
            && self.notes.is_empty()
    }
}

#[derive(Default)]
pub struct Confirmations {
    documents: BTreeMap<u64, u64>,
    reviews: BTreeMap<u64, u64>,
    scan: BTreeMap<u64, u64>,
    notes: BTreeMap<String, BTreeMap<String, NoteDraft>>,
    jobs: BTreeSet<Job>,
    numbering: BTreeMap<String, crate::viewport::Numbering>,
}

impl Confirmations {
    pub fn record(&mut self, changes: &Changes) {
        if let Some((key, generation)) = changes.document {
            self.documents.insert(key, generation);
        }
        if let Some((key, generation)) = changes.review {
            self.reviews.insert(key, generation);
        }
        if let Some((key, generation)) = changes.scan {
            self.scan.insert(key, generation);
        }
        for (tab, note) in &changes.notes {
            self.notes
                .entry(tab.clone())
                .or_default()
                .insert(note.id().to_owned(), note.clone());
        }
        self.jobs
            .extend(changes.jobs.iter().copied().chain(changes.optimize));
        if let Some((tab, numbering)) = &changes.numbering {
            self.numbering.insert(tab.clone(), numbering.clone());
        }
    }

    pub fn covers(&self, changes: &Changes) -> bool {
        changes
            .document
            .is_none_or(|(key, generation)| self.documents.get(&key) == Some(&generation))
            && changes
                .review
                .is_none_or(|(key, generation)| self.covers_review(key, generation))
            && changes
                .scan
                .is_none_or(|(key, generation)| self.scan.get(&key) == Some(&generation))
            && changes.notes.iter().all(|(t, n)| self.covers_note(t, n))
            && changes.jobs.iter().all(|job| self.jobs.contains(job))
            && changes.optimize.is_none_or(|job| self.jobs.contains(&job))
            && changes
                .numbering
                .as_ref()
                .is_none_or(|(tab, n)| self.numbering.get(tab) == Some(n))
    }

    pub fn covers_document(&self, key: u64, generation: u64) -> bool {
        self.documents.get(&key) == Some(&generation)
    }

    pub fn covers_review(&self, key: u64, generation: u64) -> bool {
        self.reviews.get(&key) == Some(&generation)
    }

    pub fn covers_note(&self, tab: &str, note: &NoteDraft) -> bool {
        self.notes.get(tab).and_then(|cards| cards.get(note.id())) == Some(note)
    }

    pub fn is_empty(&self) -> bool {
        self.documents.is_empty()
            && self.reviews.is_empty()
            && self.scan.is_empty()
            && self.notes.is_empty()
            && self.jobs.is_empty()
            && self.numbering.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_remembers_both_edited_copies_of_a_template_and_another_card() {
        let page = crate::layout::PageBox {
            view_box: [0., 0., 200., 200.],
            rotation: 0,
            user_unit: 1.,
        };
        let card = || NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        let mut first = card();
        let mut copy = first.clone();
        first.text = "first".into();
        copy.text = "copy".into();
        let mut extra = card();
        extra.text = "extra".into();
        let changes = |notes| Changes {
            notes,
            ..Default::default()
        };
        let mut left = changes(vec![("left".into(), first), ("left".into(), extra)]);
        let right = changes(vec![("right".into(), copy)]);
        let mut answers = Confirmations::default();
        answers.record(&left);
        answers.record(&right);
        assert!(answers.covers(&left) && answers.covers(&right));
        left.notes[0].1.text.push('!');
        assert!(!answers.covers(&left) && answers.covers(&right));
    }

    #[test]
    fn linked_views_share_a_decision_only_for_unchanged_edits() {
        let mut answers = Confirmations::default();
        let mut changes = Changes {
            document: Some((7, 3)),
            notes: vec![(
                "left".into(),
                NoteDraft::new(
                    2,
                    crate::layout::PageBox {
                        view_box: [0., 0., 100., 100.],
                        rotation: 0,
                        user_unit: 1.,
                    },
                    [0., 0., 50., 50.],
                    14.,
                )
                .unwrap(),
            )],
            ..Default::default()
        };
        assert!(!answers.covers(&changes));
        answers.record(&changes);
        assert!(answers.covers(&changes));
        changes.notes[0].1.text.push('!');
        assert!(!answers.covers(&changes));
        changes.notes.clear();
        assert!(answers.covers(&changes));
        changes.document = Some((7, 4));
        assert!(!answers.covers(&changes));
        changes.document = Some((9, 3));
        assert!(!answers.covers(&changes));
    }

    #[test]
    fn an_answer_about_a_job_holds_for_that_run_only() {
        let mut answers = Confirmations::default();
        let run = |run| Changes {
            jobs: vec![Job {
                document: 7,
                kind: JobKind::Ocr,
                run,
            }],
            ..Default::default()
        };
        assert!(run(1).without_save() && !Changes::default().without_save());
        assert!(!answers.covers(&run(1)));
        answers.record(&run(1));
        assert!(!answers.is_empty());
        assert!(answers.covers(&run(1)));
        assert!(!answers.covers(&run(2)), "a new run asks again");
    }
}
