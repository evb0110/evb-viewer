//! One working document's semantic history: the command ledger, the annotation store, and the Save frontier
//! that binds them to the store's byte revision (section 9.1).
//!
//! Every view of the document shares this one sequence, so a linked view's Undo or Redo replays the
//! semantic edit once. A focused text input keeps its own local undo: the shortcut reaches this history
//! only when no text is being edited (A19, A27, `useTabsShellBindings.ts`).

use super::annotations::{AnnotationCommand, AnnotationStore, Binding, Entity, Error, Frontier};
use super::ledger::{Direction, Ledger, Outcome, Registration, Source};
use super::plan::{self, Plan};
use serde_json::{Map, Value};

/// One ledger entry. File checkpoints and metadata inverses join with M18.
pub enum Command {
    Annotation(AnnotationCommand),
}

#[derive(Default)]
pub struct DocumentHistory {
    ledger: Ledger<Command>,
    annotations: AnnotationStore,
}

/// A Save in progress: what it writes, frozen when it started.
pub struct PendingSave {
    frontier: Frontier,
    pub plan: Plan,
}

impl PendingSave {
    #[cfg(test)]
    pub fn frontier(&self) -> &Frontier {
        &self.frontier
    }
}

/// How the store settled a Save that carried this history's edits.
pub enum Settled<'a> {
    /// The destination holds the edits; the writer reported these objects.
    Published(&'a [Binding]),
    /// The edits reached the working revision (S2a) but not the destination: a conflict after the
    /// working commit. They stay unsaved, and the next Save or Save As writes those bytes as they are.
    Working(&'a [Binding]),
    /// Nothing reached the working revision: stale, refused, or failed before the commit.
    Unwritten,
}

impl DocumentHistory {
    pub fn annotations(&self) -> &AnnotationStore {
        &self.annotations
    }

    pub fn can_undo(&self) -> bool {
        self.ledger.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.ledger.can_redo()
    }

    #[cfg(test)]
    pub fn annotations_mut(&mut self) -> &mut AnnotationStore {
        &mut self.annotations
    }

    #[cfg(test)]
    pub fn ledger(&self) -> &Ledger<Command> {
        &self.ledger
    }

    /// Whether anything differs from the saved file.
    pub fn dirty(&self) -> bool {
        self.annotations.has_changes_since_saved_baseline()
    }

    fn release(&mut self, discarded: Vec<Command>) {
        for command in discarded {
            match command {
                Command::Annotation(command) => self.annotations.release(&command.ids),
            }
        }
    }

    fn record(&mut self, command: AnnotationCommand) {
        let registration = Registration {
            source: Source::Annotation,
            bytes: Some(command.bytes),
            entities: Some(command.ids.clone()),
            command: Command::Annotation(command),
        };
        let discarded = self.ledger.register(registration);
        self.release(discarded);
    }

    pub fn create(&mut self, entity: Entity) -> Result<(), Error> {
        let command = self.annotations.create(entity)?;
        self.record(command);
        Ok(())
    }

    pub fn update(&mut self, id: &str, patch: Map<String, Value>, now: i64) -> Result<(), Error> {
        let command = self.annotations.update(id, patch, now)?;
        self.record(command);
        Ok(())
    }

    pub fn delete(&mut self, id: &str, now: i64) -> Result<(), Error> {
        let command = self.annotations.delete(id, now)?;
        self.record(command);
        Ok(())
    }

    /// Reverses the latest transaction, or replays the next undone one. Returns whether it changed
    /// anything.
    pub fn step(&mut self, direction: Direction) -> bool {
        let begun = match direction {
            Direction::Undo => self.ledger.begin_undo(),
            Direction::Redo => self.ledger.begin_redo(),
        };
        let Some((ticket, command)) = begun else {
            return false;
        };
        match command {
            Command::Annotation(command) => self
                .annotations
                .replay(command, direction == Direction::Undo),
        }
        let (moved, retired) = self.ledger.finish(ticket, Outcome::Done);
        self.release(retired.into_iter().collect());
        moved
    }

    pub fn undo(&mut self) -> bool {
        self.step(Direction::Undo)
    }

    pub fn redo(&mut self) -> bool {
        self.step(Direction::Redo)
    }

    /// Drops the whole timeline, as reopening the document does.
    pub fn reset(&mut self) {
        let discarded = self.ledger.reset();
        self.release(discarded);
    }

    /// Takes a read of the whole document. `revision` names the bytes read.
    pub fn read(
        &mut self,
        entities: Vec<Entity>,
        preserve_saved_baseline: bool,
        revision: Option<String>,
    ) -> Result<(), Error> {
        let forgotten =
            self.annotations
                .replace_from_document(entities, preserve_saved_baseline, revision)?;
        let discarded = self.ledger.forget(Source::Annotation, &forgotten);
        self.release(discarded);
        Ok(())
    }

    /// S1: freezes the edits this Save writes against the byte revision `revision` names. Later edits
    /// get later revisions and stay dirty.
    pub fn begin_save(&mut self, revision: Option<String>) -> PendingSave {
        let frontier = self.annotations.begin_save(revision);
        let dirty = self.annotations.dirty_entities();
        let entities: Vec<&Entity> = self.annotations.list().collect();
        let plan = plan::build(&frontier, &dirty, &entities);
        PendingSave { frontier, plan }
    }

    /// S5: records what the store did with this Save. A frontier settles once.
    pub fn settle(&mut self, save: PendingSave, settled: Settled<'_>) -> Result<(), Error> {
        let token = save.frontier.token.clone();
        match settled {
            Settled::Published(bindings) => {
                self.annotations
                    .mark_persisted(&save.frontier, bindings, token.as_deref(), false)
            }
            Settled::Working(bindings) => {
                self.annotations
                    .mark_persisted(&save.frontier, bindings, token.as_deref(), true)
            }
            Settled::Unwritten => Ok(()),
        }
    }
}

/// The key a history shortcut names, lower-cased, with its modifiers as GPUI reports them.
pub struct Keystroke<'a> {
    pub key: &'a str,
    pub control: bool,
    /// Command on macOS, the Windows key elsewhere.
    pub platform: bool,
    pub alt: bool,
    pub shift: bool,
}

/// Exactly one of Ctrl and Cmd, no Alt, and Shift as asked.
fn command_modifiers(keystroke: &Keystroke<'_>, shift: bool) -> bool {
    keystroke.control != keystroke.platform && !keystroke.alt && keystroke.shift == shift
}

/// The document history step a key press asks for. While text is being edited, the input keeps the
/// shortcut for its local undo.
pub fn shortcut(keystroke: &Keystroke<'_>, editing_text: bool) -> Option<Direction> {
    if editing_text {
        return None;
    }
    let key = keystroke.key;
    if command_modifiers(keystroke, false) {
        if key == "z" {
            return Some(Direction::Undo);
        }
        if keystroke.control && !keystroke.platform && key == "y" {
            return Some(Direction::Redo);
        }
        return None;
    }
    (command_modifiers(keystroke, true) && key == "z").then_some(Direction::Redo)
}
