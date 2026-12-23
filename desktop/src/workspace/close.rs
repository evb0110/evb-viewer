//! Closing is a decision about a particular set of edits. Keep confirmations
//! separate from the documents until every affected view agrees to close.
use crate::pilot_edit::{NoteDraft, NoteDrafts};
use std::collections::BTreeMap;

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

#[derive(Clone, Default)]
pub struct Changes {
    /// Shared document key and edit generation, independent of its views.
    pub document: Option<(u64, u64)>,
    /// A composition belongs to one tab, even in a linked document.
    pub note: Option<(String, NoteDraft)>,
}

#[derive(Default)]
pub struct Confirmations {
    documents: BTreeMap<u64, u64>,
    notes: NoteDrafts,
}

impl Confirmations {
    pub fn record(&mut self, changes: &Changes) {
        if let Some((key, generation)) = changes.document {
            self.documents.insert(key, generation);
        }
        if let Some((tab, note)) = &changes.note {
            self.notes.insert(tab.clone(), note.clone());
        }
    }

    pub fn covers(&self, changes: &Changes) -> bool {
        changes
            .document
            .is_none_or(|(key, generation)| self.documents.get(&key) == Some(&generation))
            && changes
                .note
                .as_ref()
                .is_none_or(|(tab, note)| self.notes.get(tab) == Some(note))
    }

    pub fn covers_document(&self, key: u64, generation: u64) -> bool {
        self.documents.get(&key) == Some(&generation)
    }

    pub fn covers_note(&self, tab: &str, note: &NoteDraft) -> bool {
        self.notes.get(tab) == Some(note)
    }

    pub fn is_empty(&self) -> bool {
        self.documents.is_empty() && self.notes.is_empty()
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
}
