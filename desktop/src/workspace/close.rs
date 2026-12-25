//! Closing is a decision about a particular set of edits. Keep confirmations
//! separate from the documents until every affected view agrees to close.
use crate::pilot_edit::{NoteDraft, NoteDrafts};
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
}

/// One run of a document's long job. A later run of the same document is another decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Job {
    pub document: u64,
    pub kind: JobKind,
    pub run: u64,
}

#[derive(Clone, Default)]
pub struct Changes {
    /// Shared document key and edit generation, independent of its views.
    pub document: Option<(u64, u64)>,
    /// A composition belongs to one tab, even in a linked document.
    pub note: Option<(String, NoteDraft)>,
    /// A job that closing would stop.
    pub job: Option<Job>,
}

impl Changes {
    /// Nothing is unsaved: the question is about the running job alone.
    pub fn only_job(&self) -> bool {
        self.job.is_some() && self.document.is_none() && self.note.is_none()
    }
}

#[derive(Default)]
pub struct Confirmations {
    documents: BTreeMap<u64, u64>,
    notes: NoteDrafts,
    jobs: BTreeSet<Job>,
}

impl Confirmations {
    pub fn record(&mut self, changes: &Changes) {
        if let Some((key, generation)) = changes.document {
            self.documents.insert(key, generation);
        }
        if let Some((tab, note)) = &changes.note {
            self.notes.insert(tab.clone(), note.clone());
        }
        self.jobs.extend(changes.job);
    }

    pub fn covers(&self, changes: &Changes) -> bool {
        changes
            .document
            .is_none_or(|(key, generation)| self.documents.get(&key) == Some(&generation))
            && changes
                .note
                .as_ref()
                .is_none_or(|(tab, note)| self.notes.get(tab) == Some(note))
            && changes.job.is_none_or(|job| self.jobs.contains(&job))
    }

    pub fn covers_document(&self, key: u64, generation: u64) -> bool {
        self.documents.get(&key) == Some(&generation)
    }

    pub fn covers_note(&self, tab: &str, note: &NoteDraft) -> bool {
        self.notes.get(tab) == Some(note)
    }

    pub fn is_empty(&self) -> bool {
        self.documents.is_empty() && self.notes.is_empty() && self.jobs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_views_share_a_decision_only_for_unchanged_edits() {
        let mut answers = Confirmations::default();
        let mut changes = Changes {
            document: Some((7, 3)),
            note: Some((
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
            )),
            job: None,
        };
        assert!(!answers.covers(&changes));
        answers.record(&changes);
        assert!(answers.covers(&changes));
        changes.note.as_mut().unwrap().1.text.push('!');
        assert!(!answers.covers(&changes));
        changes.note = None;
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
            job: Some(Job {
                document: 7,
                kind: JobKind::Ocr,
                run,
            }),
            ..Default::default()
        };
        assert!(run(1).only_job() && !Changes::default().only_job());
        assert!(!answers.covers(&run(1)));
        answers.record(&run(1));
        assert!(!answers.is_empty());
        assert!(answers.covers(&run(1)));
        assert!(!answers.covers(&run(2)), "a new run asks again");
    }
}
