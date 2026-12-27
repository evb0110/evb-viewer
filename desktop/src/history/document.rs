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
use crate::{layout::PageBox, ocr::session::Rest};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

/// Electron's `MAX_HISTORY_ENTRIES`: 20 file states, so at most 19 file changes can be undone.
pub const MAX_FILE_STATES: usize = 20;
/// What the other sides of the file entries may take together, beside the live state: their files on the
/// disk, and an estimate of their annotations in memory. The newest one stays whatever it takes.
pub const MAX_FILE_BYTES: u64 = 4 << 30;
pub const MAX_SIDE_MEMORY: u64 = 256 << 20;

/// One change of the document's bytes (M20; Electron `createDocumentHistory`'s file command). What lies
/// across it waits in the history (`sides`): Undo and Redo swap that side with the live one, and nothing
/// is copied. A page operation's entry (M18) also carries its page-identity delta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileCheckpoint {
    /// The page operation's map from the pages before it to those after.
    pub pages: Option<Arc<PageMap>>,
    label: Option<String>,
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

/// The side of a file entry not current now: the store revision of its bytes, and the annotations and
/// metadata over them. A Save changes the live side alone, so a side always fits the bytes it names.
#[derive(Clone)]
struct Side {
    revision: u64,
    ocr_rest: Option<Arc<Rest>>,
    inventory: Option<crate::pilot_edit::AnnotationInventory>,
    annotations: PageState,
    metadata: MetadataSide,
    /// The estimate of `annotations` in memory.
    memory: u64,
}

impl Side {
    fn new(
        revision: u64,
        annotations: PageState,
        metadata: MetadataSide,
        inventory: Option<crate::pilot_edit::AnnotationInventory>,
    ) -> Self {
        Self {
            revision,
            ocr_rest: None,
            inventory,
            memory: annotations.memory(),
            annotations,
            metadata,
        }
    }
}

#[derive(Clone)]
pub struct DocumentHistory {
    pub(crate) inventory: Option<crate::pilot_edit::AnnotationInventory>,
    /// The store revision of the bytes the live state is over; 1 is the document as opened.
    revision: u64,
    ocr_rest: Option<Arc<Rest>>,
    ledger: Ledger<Command>,
    annotations: AnnotationStore,
    next_file: u64,
    /// For each file entry, by key, the side not current now.
    sides: HashMap<u64, Arc<Side>>,
    metadata: MetadataStore,
}

impl Default for DocumentHistory {
    fn default() -> Self {
        Self {
            inventory: None,
            revision: 1,
            ocr_rest: None,
            ledger: Ledger::default(),
            annotations: AnnotationStore::default(),
            next_file: 0,
            sides: HashMap::new(),
            metadata: MetadataStore::default(),
        }
    }
}

/// A Save in progress: what it writes, frozen when it started.
#[derive(Clone)]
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

    pub fn set_locked_reply_refs(&mut self, refs: BTreeSet<String>) {
        self.annotations.set_locked_reply_refs(refs);
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn ocr_rest(&self) -> Option<&Rest> {
        self.ocr_rest.as_deref()
    }

    pub fn set_ocr_rest(&mut self, rest: Option<Rest>) {
        self.ocr_rest = rest.map(Arc::new);
    }

    /// The live state is now over `revision`: a Save wrote it, or a recovery opened it.
    pub fn set_revision(&mut self, revision: u64) {
        self.revision = revision;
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

    /// Whether recovered metadata that waits for a read of the PDF is all the destination lacks.
    pub fn only_metadata_waits(&self) -> bool {
        !self.annotations.has_changes_since_saved_baseline() && self.metadata.only_waits()
    }

    /// Whether the bytes of `revision` lack anything of the live state: what a recovery draft records.
    /// After Undo across a Save the live state can equal the saved file and still not be in them.
    pub fn pending(&self) -> bool {
        self.annotations
            .pending_changes()
            .iter()
            .any(|(_, fields)| !fields.is_empty())
            || !self.metadata.unsaved().is_empty()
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
        self.free_deleted_pictures();
    }

    /// Leaves the bytes of a picture whose deletion is saved to the one list that limits them. The steps
    /// of a picture that list dropped, and no file names, go with it.
    fn free_deleted_pictures(&mut self) {
        let (gone, images) = self.annotations.deleted_pictures();
        if !images.is_empty() {
            for command in self.ledger.commands_mut() {
                if let Command::Annotation(command) = command {
                    command.refer_to(&images);
                }
            }
        }
        if !gone.is_empty() {
            let discarded = self.ledger.forget(Source::Annotation, &gone);
            self.release(discarded);
        }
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

    pub fn step_key(&self) -> Option<u64> {
        self.ledger.last_applied_key()
    }

    /// Makes one Undo step of the annotation edits recorded after the step `key`.
    pub fn join_steps(&mut self, key: Option<u64>) {
        let mut shared = Vec::new();
        self.ledger.join_applied(key, |first, next| {
            let (Command::Annotation(first), Command::Annotation(next)) = (first, next) else {
                unreachable!("only annotation edits are made as one step");
            };
            shared.push(first.join(next));
            first.bytes
        });
        for ids in shared {
            self.annotations.release(&ids);
        }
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

    /// Records new bytes, revision `after`, under the same live state: what is unsaved stays unsaved.
    pub fn record_file(&mut self, after: u64) {
        let side = Side::new(
            self.revision,
            self.annotations.side(),
            self.metadata.side(),
            self.inventory.clone(),
        );
        self.record_checkpoint(after, None, side);
    }

    /// Records a page operation that made revision `after` (M18). The edits were written into its bytes
    /// first; `parsed` is the read of them, and becomes the live state. Undo swaps the state before back.
    pub fn record_pages(
        &mut self,
        after: u64,
        map: PageMap,
        parsed: Vec<Entity>,
        metadata: Metadata,
        read_revision: Option<String>,
        pages: &[PageBox],
    ) -> Result<u64, Error> {
        let side = Side::new(
            self.revision,
            self.annotations.take_pages(parsed, read_revision, pages)?,
            self.metadata.take_pages(metadata),
            self.inventory.take(),
        );
        Ok(self.record_checkpoint(after, Some(Arc::new(map)), side))
    }

    fn record_checkpoint(
        &mut self,
        after: u64,
        pages: Option<Arc<PageMap>>,
        mut side: Side,
    ) -> u64 {
        self.next_file += 1;
        let key = self.next_file;
        self.revision = after;
        side.ocr_rest = self.ocr_rest.take();
        self.sides.insert(key, Arc::new(side));
        let checkpoint = FileCheckpoint {
            pages,
            key,
            label: None,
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
        while self.files().count() >= MAX_FILE_STATES {
            self.drop_oldest_file();
        }
        while self.files().count() > 1
            && self.sides.values().map(|side| side.memory).sum::<u64>() > MAX_SIDE_MEMORY
        {
            self.drop_oldest_file();
        }
        key
    }

    /// Drops the oldest file entries while the files across them, `sizes` by revision, take more than
    /// `MAX_FILE_BYTES`. The store lets those files go at its next change of the kept revisions.
    pub fn limit_file_bytes(&mut self, sizes: &BTreeMap<u64, u64>) {
        while self.files().count() > 1
            && self
                .file_revisions()
                .iter()
                .filter_map(|revision| sizes.get(revision))
                .sum::<u64>()
                > MAX_FILE_BYTES
        {
            self.drop_oldest_file();
        }
    }

    fn drop_oldest_file(&mut self) {
        let Some(oldest) = self.files().next().cloned() else {
            return;
        };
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

    fn files(&self) -> impl Iterator<Item = &FileCheckpoint> {
        self.ledger.commands().filter_map(|command| match command {
            Command::File(checkpoint) => Some(checkpoint),
            Command::Annotation(_) | Command::Metadata(_) => None,
        })
    }

    /// The store revisions across the file entries: what the store must keep beside the current one.
    pub fn file_revisions(&self) -> BTreeSet<u64> {
        self.sides.values().map(|side| side.revision).collect()
    }

    pub fn label_page_change(&mut self, label: String) {
        if let Some(Command::File(file)) = self.ledger.commands_mut().next_back() {
            file.label = Some(label);
        }
    }

    pub fn step_label(&self, direction: Direction) -> Option<String> {
        Some(match self.ledger.next_command(direction)? {
            Command::File(file) => file.label.clone().unwrap_or_else(|| "File change".into()),
            Command::Metadata(_) => "Metadata change".into(),
            Command::Annotation(_) => self.next_annotations(direction).next().map_or_else(
                || "Annotation change".into(),
                |e| format!("{:?} on page {}", e.kind, e.page_index + 1),
            ),
        })
    }

    /// The file entry the next step in `direction` crosses, if that is what it does.
    pub fn next_file(&self, direction: Direction) -> Option<&FileCheckpoint> {
        match self.ledger.next_command(direction)? {
            Command::File(checkpoint) => Some(checkpoint),
            Command::Annotation(_) | Command::Metadata(_) => None,
        }
    }

    /// The annotations the next step in `direction` changes, as it leaves them.
    pub fn next_annotations(&self, direction: Direction) -> impl Iterator<Item = &Entity> {
        let command = match self.ledger.next_command(direction) {
            Some(Command::Annotation(command)) => Some(command),
            _ => None,
        };
        command
            .into_iter()
            .flat_map(move |command| command.outcome(direction == Direction::Undo))
    }

    /// Makes the newest file entry the one of a page operation, so its steps move pages.
    #[cfg(test)]
    pub fn page_map_for_test(&mut self, map: PageMap) {
        let newest = self
            .ledger
            .commands_mut()
            .rev()
            .find_map(|command| match command {
                Command::File(checkpoint) => Some(checkpoint),
                _ => None,
            });
        newest.expect("a file entry").pages = Some(Arc::new(map));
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

    /// Reverses the latest transaction, or replays the next undone one. Returns whether it changed
    /// anything. Crossing a file entry changes `revision`: the caller makes that one current in the store
    /// before it keeps this history (`PilotEdit::step`).
    pub fn step(&mut self, direction: Direction) -> bool {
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
        match command {
            Command::Annotation(command) => {
                self.annotations
                    .replay(command, direction == Direction::Undo);
            }
            Command::File(checkpoint) => {
                let side = self
                    .sides
                    .get_mut(&checkpoint.key)
                    .expect("a file entry has its other side");
                let side = Arc::make_mut(side);
                std::mem::swap(&mut self.revision, &mut side.revision);
                std::mem::swap(&mut self.ocr_rest, &mut side.ocr_rest);
                std::mem::swap(&mut self.inventory, &mut side.inventory);
                self.annotations.exchange(&mut side.annotations);
                side.memory = side.annotations.memory();
                self.metadata.exchange(&mut side.metadata);
            }
            Command::Metadata(command) => {
                self.metadata.replay(command, direction == Direction::Undo);
            }
        }
        let changed = self.ledger.finish(ticket, Outcome::Done).0;
        self.free_deleted_pictures();
        changed
    }

    pub fn undo(&mut self) -> bool {
        self.step(Direction::Undo)
    }

    pub fn redo(&mut self) -> bool {
        self.step(Direction::Redo)
    }

    /// Drops the whole timeline, as reopening the document does.
    pub fn reset(&mut self) {
        self.ocr_rest = None;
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

    /// The pixels of the pictures whose deletion a settled Save wrote, for Undo.
    pub fn keep_pictures(&mut self, pictures: Vec<(String, Arc<str>)>) {
        self.annotations.keep_pictures(pictures);
        self.free_deleted_pictures();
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
                self.annotations.mark_persisted(
                    &save.frontier,
                    bindings,
                    token.as_deref(),
                    false,
                )?;
            }
            Settled::Working(bindings) => {
                self.annotations.mark_persisted(
                    &save.frontier,
                    bindings,
                    token.as_deref(),
                    true,
                )?;
            }
            Settled::Unwritten => self.annotations.abandon(save.frontier),
        }
        self.free_deleted_pictures();
        Ok(())
    }
}

#[test]
fn unreadable_page_warnings_follow_move_removal_undo_and_redo() {
    use crate::pilot_edit::kinds::blank_inventory;
    let mut history = DocumentHistory::default();
    let mut initial = blank_inventory(3).2;
    initial.unreadable_pages.push(1);
    initial.complete = false;
    history.inventory = Some(initial.clone());
    let mut moved = initial.clone();
    moved.unreadable_pages = vec![2];
    history
        .record_pages(
            2,
            PageMap::reorder(&[0, 2, 1]).unwrap(),
            vec![],
            Metadata::default(),
            None,
            &[],
        )
        .unwrap();
    history.label_page_change("reorder pages".into());
    history.inventory = Some(moved.clone());
    history
        .record_pages(
            3,
            PageMap::delete(3, &[2]).unwrap(),
            vec![],
            Metadata::default(),
            None,
            &[],
        )
        .unwrap();
    history.label_page_change("delete page 3".into());
    history.inventory = Some(blank_inventory(2).2);
    assert!(history.undo());
    assert_eq!(
        history.step_label(Direction::Undo).as_deref(),
        Some("reorder pages")
    );
    assert_eq!(
        history.step_label(Direction::Redo).as_deref(),
        Some("delete page 3")
    );
    assert_eq!(history.inventory.as_ref(), Some(&moved));
    assert!(history.undo());
    assert_eq!(history.inventory.as_ref(), Some(&initial));
    assert!(history.redo());
    assert_eq!(history.inventory.as_ref(), Some(&moved));
    assert!(history.redo());
    assert!(history.inventory.unwrap().complete);
}
