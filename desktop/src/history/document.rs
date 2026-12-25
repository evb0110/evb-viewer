//! One working document's semantic history: the command ledger, the annotation store, and the Save frontier
//! that binds them to the store's byte revision (section 9.1).
//!
//! Every view of the document shares this one sequence, so a linked view's Undo or Redo replays the
//! semantic edit once (A19, A27). A focused text input keeps its own local undo: the shell's command
//! model (`shell::commands`) disables document Undo and Redo while a field is focused.

use super::annotations::{
    AnnotationCommand, AnnotationStore, Binding, Entity, Error, Frontier, PageState,
};
use super::ledger::{Direction, Ledger, Outcome, Registration, Source};
use super::metadata::{Metadata, MetadataCommand, MetadataSide, MetadataStore};
use super::pages::PageMap;
use super::plan::{self, Plan};
use crate::layout::PageBox;
use serde_json::{Map, Value};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

/// Electron's `MAX_HISTORY_ENTRIES`: 20 file states, so at most 19 file changes can be undone.
pub const MAX_FILE_STATES: usize = 20;

/// One change of the document's bytes between two revisions its store keeps (M20; Electron
/// `createDocumentHistory`'s file command). Undo makes `before` current again and Redo `after`; nothing
/// is copied. Revision 1 is the destination's own bytes. A page operation's entry (M18) also carries
/// its page-identity delta, and the annotations of its other side wait in the history (`sides`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileCheckpoint {
    pub before: u64,
    pub after: u64,
    /// The page operation's map from `before`'s pages to `after`'s.
    pub pages: Option<Arc<PageMap>>,
    key: u64,
}

impl FileCheckpoint {
    pub fn key(&self) -> u64 {
        self.key
    }

    fn entity(&self) -> String {
        format!("file-{}", self.key)
    }
}

/// One ledger entry.
#[derive(Clone)]
pub enum Command {
    Annotation(AnnotationCommand),
    File(FileCheckpoint),
    /// Page labels, bookmarks and the opening page, before and after (M18).
    Metadata(MetadataCommand),
}

/// The side of a page operation not current now: its annotations and its metadata.
#[derive(Clone, Default)]
struct Side {
    annotations: PageState,
    metadata: MetadataSide,
}

#[derive(Clone, Default)]
pub struct DocumentHistory {
    ledger: Ledger<Command>,
    annotations: AnnotationStore,
    next_file: u64,
    /// For each page operation's entry, by key, the live state of the side not current now.
    sides: HashMap<u64, Arc<Side>>,
    metadata: MetadataStore,
}

/// A Save in progress: what it writes, frozen when it started.
pub struct PendingSave {
    frontier: Frontier,
    pub plan: Plan,
    /// The metadata this Save writes, frozen when it started.
    pub metadata: Arc<Metadata>,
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

    pub fn metadata(&self) -> &MetadataStore {
        &self.metadata
    }

    /// Takes the metadata read of the bytes; with `preserve_saved_baseline` only the working bytes'.
    pub fn read_metadata(&mut self, read: Metadata, preserve_saved_baseline: bool) {
        self.metadata.read(read, preserve_saved_baseline);
    }

    /// Keeps metadata parts recovered after a crash for the first read.
    pub fn recover_metadata(&mut self, parts: super::metadata::Recovered) {
        self.metadata.recover(parts);
    }

    /// Makes `next` the metadata as one undoable command; false when nothing changes.
    pub fn set_metadata(&mut self, next: Metadata) -> bool {
        let Some(command) = self.metadata.set(next) else {
            return false;
        };
        let registration = Registration {
            source: Source::Metadata,
            bytes: Some(command.bytes()),
            entities: None,
            command: Command::Metadata(command),
        };
        let discarded = self.ledger.register(registration);
        self.release(discarded);
        true
    }

    pub fn can_undo(&self) -> bool {
        self.ledger.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.ledger.can_redo()
    }

    pub fn last_command_key(&self) -> Option<u64> {
        self.ledger.last_applied_key()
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
        self.annotations.has_changes_since_saved_baseline() || self.metadata.dirty()
    }

    fn release(&mut self, discarded: Vec<Command>) {
        for command in discarded {
            match command {
                Command::Annotation(command) => self.annotations.release(&command.ids),
                // The store keeps what `file_revisions` names; the caller retains them again.
                Command::File(checkpoint) => {
                    self.sides.remove(&checkpoint.key);
                }
                Command::Metadata(_) => {}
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

    /// Updates `id` and folds its `after` snapshot into `session_key` when that
    /// entry is still the newest applied annotation command for `id`, keeping
    /// one undo step per writing session across repeated Saves.
    pub fn update_coalesced(
        &mut self,
        id: &str,
        patch: Map<String, Value>,
        now: i64,
        session_key: Option<u64>,
    ) -> Result<Option<u64>, Error> {
        let command = self.annotations.update(id, patch, now)?;
        if let Some(key) = session_key
            && let Some(discarded) = self.ledger.coalesce_applied(key, |existing| {
                let Command::Annotation(existing) = existing else {
                    return None;
                };
                existing
                    .coalesce_single(id, &command)
                    .then_some(existing.bytes)
            })
        {
            self.annotations.release(&command.ids);
            self.release(discarded);
            return Ok(Some(key));
        }
        self.record(command);
        Ok(self.ledger.last_applied_key())
    }

    pub fn batch(
        &mut self,
        edits: Vec<(String, Map<String, Value>, bool)>,
        now: i64,
    ) -> Result<(), Error> {
        let command = self.annotations.batch(edits, now)?;
        self.record(command);
        Ok(())
    }

    pub fn delete(&mut self, id: &str, now: i64) -> Result<(), Error> {
        let command = self.annotations.delete(id, now)?;
        self.record(command);
        Ok(())
    }

    /// Records a change of the bytes from revision `before` to `after`.
    pub fn record_file(&mut self, before: u64, after: u64) {
        self.record_checkpoint(before, after, None);
    }

    /// Records a page operation from revision `before` to `after` (M18). The edits were written into
    /// `after`'s bytes first; `parsed` is the read of them, and becomes the live state. Undo swaps the
    /// state before back.
    #[allow(clippy::too_many_arguments)]
    pub fn record_pages(
        &mut self,
        before: u64,
        after: u64,
        map: PageMap,
        parsed: Vec<Entity>,
        metadata: Metadata,
        read_revision: Option<String>,
        pages: &[PageBox],
    ) -> Result<u64, Error> {
        let annotations = self.annotations.take_pages(parsed, read_revision, pages)?;
        let metadata = self.metadata.take_pages(metadata);
        let key = self.record_checkpoint(before, after, Some(Arc::new(map)));
        self.sides.insert(
            key,
            Arc::new(Side {
                annotations,
                metadata,
            }),
        );
        Ok(key)
    }

    fn record_checkpoint(&mut self, before: u64, after: u64, pages: Option<Arc<PageMap>>) -> u64 {
        self.next_file += 1;
        let key = self.next_file;
        let checkpoint = FileCheckpoint {
            before,
            after,
            pages,
            key,
        };
        let registration = Registration {
            source: Source::File,
            bytes: None,
            entities: Some(BTreeSet::from([checkpoint.entity()])),
            command: Command::File(checkpoint),
        };
        let discarded = self.ledger.register(registration);
        self.release(discarded);
        // `pushHistoryEntry`: the oldest file state goes once there are as many as the bound.
        loop {
            let files: Vec<&FileCheckpoint> = self.files().collect();
            if files.len() <= 1 || files.len() < MAX_FILE_STATES {
                break;
            }
            let oldest = files[0].clone();
            // Older entries than a page operation's belong to the numbering before it.
            let discarded = if oldest.pages.is_some() {
                self.ledger.drop_through(
                    |command| matches!(command, Command::File(file) if file.key == oldest.key),
                )
            } else {
                self.ledger
                    .forget(Source::File, &BTreeSet::from([oldest.entity()]))
            };
            self.release(discarded);
        }
        key
    }

    fn files(&self) -> impl Iterator<Item = &FileCheckpoint> {
        self.ledger.commands().filter_map(|command| match command {
            Command::File(checkpoint) => Some(checkpoint),
            Command::Annotation(_) | Command::Metadata(_) => None,
        })
    }

    /// The store revisions the file entries name: what the store must keep.
    pub fn file_revisions(&self) -> BTreeSet<u64> {
        self.files()
            .flat_map(|checkpoint| [checkpoint.before, checkpoint.after])
            .collect()
    }

    /// Reverses the latest transaction, or replays the next undone one. Returns whether it changed
    /// anything. A file entry has no bytes here, so it finds no work; see `step_with`.
    pub fn step(&mut self, direction: Direction) -> bool {
        self.step_with(direction, &mut |_, _| Outcome::NoWork)
    }

    /// Check the metadata target before beginning a ledger inverse. File
    /// entries restore their actual bytes and matching metadata side, not
    /// a newly generated bookmark tree.
    pub(crate) fn bookmark_step_allowed(&self, direction: Direction) -> bool {
        let Some(Command::Metadata(command)) = self.ledger.next_command(direction) else {
            return true;
        };
        let next = match direction {
            Direction::Undo => &command.before,
            Direction::Redo => &command.after,
        };
        self.metadata.bookmark_target_allowed(next)
    }

    /// As `step`, with `file` making a file entry's revision current in the store.
    pub fn step_with(
        &mut self,
        direction: Direction,
        file: &mut dyn FnMut(&FileCheckpoint, Direction) -> Outcome,
    ) -> bool {
        if !self.bookmark_step_allowed(direction) {
            return false;
        }
        let begun = match direction {
            Direction::Undo => self.ledger.begin_undo(),
            Direction::Redo => self.ledger.begin_redo(),
        };
        let Some((ticket, command)) = begun else {
            return false;
        };
        let mut page_entry = None;
        let outcome = match command {
            Command::Annotation(command) => {
                self.annotations
                    .replay(command, direction == Direction::Undo);
                Outcome::Done
            }
            Command::File(checkpoint) => {
                page_entry = checkpoint.pages.is_some().then_some(checkpoint.key);
                file(checkpoint, direction)
            }
            Command::Metadata(command) => {
                self.metadata.replay(command, direction == Direction::Undo);
                Outcome::Done
            }
        };
        let done = matches!(outcome, Outcome::Done);
        let (moved, retired) = self.ledger.finish(ticket, outcome);
        if let Some(key) = page_entry {
            if done && let Some(side) = self.sides.get_mut(&key) {
                let side = Arc::make_mut(side);
                self.annotations.exchange(&mut side.annotations);
                self.metadata.exchange(&mut side.metadata);
            }
            // A page operation that left the timeline takes what lies beyond it in the other numbering.
            if retired.is_some() {
                let beyond = self.ledger.cut(direction);
                self.release(beyond);
            }
        }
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
        pages: &[PageBox],
        recovering: bool,
    ) -> Result<(), Error> {
        let forgotten = self.annotations.replace_from_document(
            entities,
            preserve_saved_baseline,
            revision,
            pages,
            recovering,
        )?;
        let discarded = self.ledger.forget(Source::Annotation, &forgotten);
        self.release(discarded);
        Ok(())
    }

    /// Takes drafts recovered after a crash: each entity as it was, and for a recovered deletion of a saved
    /// annotation the saved form it removes, so the document reads changed exactly where it was.
    pub fn recover(
        &mut self,
        entities: Vec<Entity>,
        changed_fields: HashMap<String, BTreeSet<String>>,
    ) {
        for entity in entities.iter().filter(|entity| {
            entity.deleted && (entity.persisted_revision >= 0 || entity.identity.pdf_ref.is_some())
        }) {
            let saved = Entity {
                deleted: false,
                revision: entity.persisted_revision.max(0),
                persisted_revision: entity.persisted_revision.max(0),
                ..entity.clone()
            };
            self.annotations.import(saved, false);
        }
        for entity in entities {
            self.annotations.import(entity, true);
        }
        self.annotations.set_recovered_changes(changed_fields);
    }

    /// S1: freezes the edits this Save writes against the byte revision `revision` names. Later edits
    /// get later revisions and stay dirty.
    pub fn begin_save(&mut self, revision: Option<String>) -> PendingSave {
        let frontier = self.annotations.begin_save(revision);
        let dirty = self.annotations.dirty_entities();
        let entities: Vec<&Entity> = self.annotations.list().collect();
        let plan = plan::build(&dirty, &entities);
        PendingSave {
            frontier,
            plan,
            metadata: self.metadata.frozen(),
        }
    }

    /// What the working bytes lack, as a Save would write it, without freezing a frontier: a page
    /// operation writes it into its input first (M18), and its file entry keeps the state before.
    pub fn pending_plan(&self) -> Plan {
        let dirty = self.annotations.dirty_entities();
        let entities: Vec<&Entity> = self.annotations.list().collect();
        plan::build(&dirty, &entities)
    }

    /// Takes over the running Saves of `current`, the history this one replaces.
    pub fn keep_saves_of(&mut self, current: &Self) {
        self.annotations.keep_saves_of(&current.annotations);
    }

    /// S5: records what the store did with this Save. A frontier settles once.
    pub fn settle(&mut self, save: PendingSave, settled: Settled<'_>) -> Result<(), Error> {
        let token = save.frontier.token.clone();
        match &settled {
            Settled::Published(_) => self.metadata.settle(save.metadata.clone(), false),
            Settled::Working(_) => self.metadata.settle(save.metadata.clone(), true),
            Settled::Unwritten => {}
        }
        match settled {
            Settled::Published(bindings) => {
                self.annotations
                    .mark_persisted(&save.frontier, bindings, token.as_deref(), false)
            }
            Settled::Working(bindings) => {
                self.annotations
                    .mark_persisted(&save.frontier, bindings, token.as_deref(), true)
            }
            Settled::Unwritten => {
                self.annotations.abandon(save.frontier);
                Ok(())
            }
        }
    }
}
