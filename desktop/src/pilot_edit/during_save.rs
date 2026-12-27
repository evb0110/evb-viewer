//! The unsaved work of a document while a Save runs. The Save's worker holds the store directory all that
//! time, so the edits and open notes pass through here: the Save's commit takes the latest ones for the
//! revision it makes, and what is typed on is written beside the drafts until the Save is over.
use super::{Error, NoteDrafts, PilotEdit, StoreError, recovery, store_error};
use crate::{
    history::{
        annotations::Binding,
        document::{PendingSave, Settled},
    },
    store::meanwhile::Meanwhile,
};
use futures::channel::mpsc;
use serde_json::Value;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone)]
pub struct DuringSave(Arc<Shared>);

struct Shared {
    latest: Mutex<Latest>,
    /// One writer at a time, so that an older state never replaces a newer one.
    writing: Mutex<()>,
    receipts: Mutex<Option<mpsc::UnboundedSender<SaveEvent>>>,
    shrinking: AtomicBool,
}

/// The state a write was of, and whether the disk has it.
pub type SideWrite = (u64, Result<(), Error>);

pub enum SaveEvent {
    Written(SideWrite),
    ShrinkingChanged,
}

struct Latest {
    edits: PilotEdit,
    notes: NoteDrafts,
    /// Counts the states; `written` is the one the disk has.
    state: u64,
    written: u64,
    /// A `write` is on its way that will take the latest state.
    writer_waits: bool,
    place: Option<Place>,
    settling: Option<Arc<Settling>>,
}

#[derive(Clone)]
struct Place {
    files: Meanwhile,
    document: String,
    revision: u64,
}

/// The revision the Save is about to commit, and what it writes there.
struct Settling {
    revision: u64,
    save: PendingSave,
    bindings: Vec<Binding>,
}

impl DuringSave {
    pub(super) fn new(edits: PilotEdit) -> Self {
        Self(Arc::new(Shared {
            latest: Mutex::new(Latest {
                edits,
                notes: NoteDrafts::new(),
                state: 1,
                written: 0,
                writer_waits: false,
                place: None,
                settling: None,
            }),
            writing: Mutex::default(),
            receipts: Mutex::default(),
            shrinking: AtomicBool::new(false),
        }))
    }

    /// How each write from now on ended, until the Save is over. A later state holds all of an earlier one.
    pub fn receipts(&self) -> mpsc::UnboundedReceiver<SaveEvent> {
        let (sender, receiver) = mpsc::unbounded();
        *self.0.receipts.lock().unwrap() = Some(sender);
        receiver
    }

    fn report(&self, state: u64, result: Result<(), Error>) {
        self.notify(SaveEvent::Written((state, result)));
    }

    fn notify(&self, event: SaveEvent) {
        if let Some(receipts) = &*self.0.receipts.lock().unwrap() {
            // A document that closed asks no more.
            let _ = receipts.unbounded_send(event);
        }
    }

    pub fn shrinking(&self) -> bool {
        self.0.shrinking.load(Ordering::Acquire)
    }

    /// Only one of Skip and adoption can take the result of this Save.
    pub fn finish_shrinking(&self) -> bool {
        let active = self.0.shrinking.swap(false, Ordering::AcqRel);
        if active {
            self.notify(SaveEvent::ShrinkingChanged);
        }
        active
    }

    pub(crate) fn smaller_copy<T>(
        &self,
        work: impl FnOnce(&dyn Fn() -> bool) -> Option<T>,
    ) -> Option<T> {
        self.0.shrinking.store(true, Ordering::Release);
        self.notify(SaveEvent::ShrinkingChanged);
        let result = work(&|| !self.shrinking());
        if self.finish_shrinking() {
            result
        } else {
            None
        }
    }

    /// The reader went on. Gives the number of the state, and whether the caller has to start a `write` for
    /// it: one that waits already brings it to the disk too, and on a slow disk each would hold a worker
    /// thread.
    #[must_use]
    pub fn update(&self, edits: PilotEdit, notes: NoteDrafts) -> (u64, bool) {
        let mut latest = self.0.latest.lock().unwrap();
        latest.edits = edits;
        latest.notes = notes;
        latest.state += 1;
        let needs_writer = !std::mem::replace(&mut latest.writer_waits, true);
        (latest.state, needs_writer)
    }

    /// Whether the disk has exactly the present state.
    pub fn is_written(&self) -> bool {
        let latest = self.0.latest.lock().unwrap();
        latest.written == latest.state
    }

    /// The drafts on the disk hold the present state already.
    pub fn mark_stored(&self) {
        let mut latest = self.0.latest.lock().unwrap();
        latest.written = latest.state;
    }

    /// Writes the latest state, if the disk does not have it. Before the worker has the directory there is
    /// no place for it, and the worker writes it then. Encodes and syncs files: only for a worker.
    /// Tells whether the disk has it now.
    pub fn write(&self) -> bool {
        let _writer = self.0.writing.lock().unwrap();
        self.0.latest.lock().unwrap().writer_waits = false;
        loop {
            let (edits, notes, state, place, settling) = {
                let latest = self.0.latest.lock().unwrap();
                if latest.written == latest.state {
                    return true;
                }
                let Some(place) = latest.place.clone() else {
                    return false;
                };
                (
                    latest.edits.clone(),
                    latest.notes.clone(),
                    latest.state,
                    place,
                    latest.settling.clone(),
                )
            };
            // A start after a crash finds the one revision or the other.
            let states = || -> Result<_, Error> {
                let mut states = Vec::new();
                if let Some(settling) = &settling {
                    let revision = settling.revision;
                    let after = record(
                        edits.clone(),
                        &notes,
                        Some(settling),
                        &place.document,
                        revision,
                    )?;
                    states.push((revision, after));
                }
                let revision = place.revision;
                let before = record(edits, &notes, None, &place.document, revision)?;
                states.push((revision, before));
                Ok(states)
            };
            let written = states().and_then(|states| {
                let written = place.files.write(&states);
                written.map_err(|error| store_error(StoreError::Io(error)))
            });
            if let Err(error) = written {
                log::warn!("Cannot write what was edited during a Save: {error}");
                self.report(state, Err(error));
                return false;
            }
            self.0.latest.lock().unwrap().written = state;
            self.report(state, Ok(()));
        }
    }

    #[cfg(test)]
    pub fn notes_for_test(&self) -> NoteDrafts {
        self.0.latest.lock().unwrap().notes.clone()
    }

    pub(super) fn begin(&self, files: Meanwhile, document: &str, revision: u64) {
        self.0.latest.lock().unwrap().place = Some(Place {
            files,
            document: document.to_owned(),
            revision,
        });
    }

    /// Writes the present state even if the drafts hold it.
    pub(super) fn write_anew(&self) -> bool {
        self.0.latest.lock().unwrap().state += 1;
        self.write()
    }

    /// The Save is about to commit `revision`: the drafts for that commit, with the latest open notes, and the
    /// ids of the notes too long for them.
    pub(super) fn settle(
        &self,
        save: PendingSave,
        bindings: Vec<Binding>,
        revision: u64,
    ) -> Result<(Value, Vec<String>), Error> {
        let settling = Arc::new(Settling {
            revision,
            save,
            bindings,
        });
        let (edits, mut notes, document) = {
            let mut latest = self.0.latest.lock().unwrap();
            latest.settling = Some(settling.clone());
            let document = latest.place.as_ref().map(|place| place.document.clone());
            (
                latest.edits.clone(),
                latest.notes.clone(),
                document.unwrap_or_default(),
            )
        };
        // Such a note must not stop the Save.
        let mut outgrown = Vec::new();
        notes.retain(|_, note| {
            let is_too_long = recovery::is_too_long(note);
            if is_too_long {
                outgrown.push(note.id().to_owned());
            }
            !is_too_long
        });
        let drafts = record(edits, &notes, Some(&settling), &document, revision)?;
        Ok((drafts, outgrown))
    }

    /// The Save is over: no further write starts here. One that runs has nothing the next drafts lack.
    pub fn end(&self) {
        self.0.latest.lock().unwrap().place = None;
        *self.0.receipts.lock().unwrap() = None;
    }
}

/// The drafts over `revision`; `null` where they hold nothing.
fn record(
    mut edits: PilotEdit,
    notes: &NoteDrafts,
    settling: Option<&Settling>,
    document: &str,
    revision: u64,
) -> Result<Value, Error> {
    if let Some(settling) = settling {
        let history = Arc::make_mut(&mut edits.history);
        history
            .settle(settling.save.clone(), Settled::Working(&settling.bindings))
            .map_err(|error| Error::new("history", error))?;
        history.set_revision(revision);
    }
    Ok(recovery::encode(&edits, notes, document, revision)?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The disk is slow and the reader types on: one writer waits, not one for each key.
    #[test]
    fn one_writer_waits_however_much_is_typed() {
        let edits = PilotEdit::new("book.pdf".into(), None);
        let during = DuringSave::new(edits.clone());
        let type_on = || during.update(edits.clone(), NoteDrafts::new());
        let disk = during.0.writing.lock().unwrap();
        assert_eq!((0..10).filter(|_| type_on().1).count(), 1);
        drop(disk);
        during.write();
        assert!(type_on().1, "a writer that has begun may have missed it");
    }
}
