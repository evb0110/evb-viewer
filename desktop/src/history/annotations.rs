//! The canonical annotations of one document and their save frontier: `annotationStore.ts`,
//! `annotationEntityTable.ts` and `annotationPersistenceIdentityLedger.ts`.
//!
//! Each entity has a `revision`, bumped by every accepted change, and a `persisted_revision`, the revision
//! the working bytes hold. Save freezes a frontier (the revisions and saved entries at that moment);
//! acknowledging it marks exactly those revisions persisted and binds the PDF object references the writer
//! reports. A later edit keeps a higher revision and stays dirty. Deleted entities stay as tombstones while
//! a command can still restore them, so undo after a save recreates the annotation without its retired
//! object reference.
//!
//! The semantic comparison is `semantic.rs`. A page operation (M18) takes the read of its result as the
//! live state, and its Undo swaps the state before back (`take_pages`, `exchange`).

use crate::layout::PageBox;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

/// What Undo keeps of deleted pictures in one document, in base64.
pub const MAX_KEPT_PICTURES: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    TextBox,
    Note,
    TextMarkup,
    PlacedImage,
    Shape,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub id: String,
    /// The PDF object the working bytes hold it under, `N G R` or the writer's compact form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_ref: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entity {
    pub kind: Kind,
    pub identity: Identity,
    pub page_index: u32,
    pub revision: i64,
    pub persisted_revision: i64,
    pub deleted: bool,
    #[serde(default)]
    pub author: Option<String>,
    /// A shape the writer created without an object reference yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub materialized: bool,
    /// Shared base64 bytes for an unsaved placed raster image, kept outside
    /// `fields` so undo/redo snapshots share one `Arc<str>` by reference and
    /// command byte accounting does not evict prior undo history.
    #[serde(skip)]
    pub image_data: Option<Arc<str>>,
    /// The kind's own fields, as the TypeScript entity names them.
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RecoveryFile {
    Proven,
    Metadata,
    Changed,
}

impl Entity {
    /// Moves an inline `fields.image.dataBase64` payload into the shared
    /// `image_data` handle so cloning and command byte estimation never copy or
    /// charge the raster blob.
    pub fn detach_image_data(&mut self) {
        let Some(image) = self.fields.get_mut("image").and_then(Value::as_object_mut) else {
            return;
        };
        if let Some(Value::String(data)) = image.remove("dataBase64") {
            self.image_data = Some(Arc::from(data));
        }
    }

    /// Returns the base64 raster bytes for an unsaved placed image, whether
    /// held in the shared `image_data` handle or inline in `fields.image`.
    pub fn image_data_base64(&self) -> Option<&str> {
        self.image_data.as_deref().or_else(|| {
            self.fields
                .get("image")
                .and_then(|image| image.get("dataBase64"))
                .and_then(Value::as_str)
        })
    }

    /// The image object of a picture read from a file.
    pub fn saved_object(&self) -> Option<(u64, u64)> {
        let image = self.fields.get("image")?;
        Some((
            image.get("objectNumber")?.as_u64()?,
            image.get("generationNumber")?.as_u64()?,
        ))
    }

    /// Copies the shared `image_data` handle back into `fields.image.dataBase64`
    /// when encoding a portable on-disk draft.
    pub fn materialize_image_data(&mut self) {
        let Some(data) = self.image_data.as_deref() else {
            return;
        };
        if let Some(image) = self.fields.get_mut("image").and_then(Value::as_object_mut) {
            image.insert("dataBase64".into(), Value::String(data.to_owned()));
        }
    }

    /// The imported FreeText appearance belongs to the values it came
    /// with. Removing it in the command lets Undo restore it with them.
    fn patch(&mut self, fields: Map<String, Value>) {
        if self.kind == Kind::TextBox
            && fields
                .iter()
                .any(|(key, value)| !super::semantic::keeps_label_paint(self, key, value))
        {
            self.fields.remove("recoveryData");
        }
        if fields.contains_key("image") {
            self.image_data = None;
        }
        self.fields.extend(fields);
        self.detach_image_data();
    }

    pub fn is_dirty(&self) -> bool {
        self.revision > self.persisted_revision
    }

    /// PDF names are page-local. A rewrite can give a removed annotation's
    /// editor ID to the first surviving namesake, even at the same ordinal.
    pub(crate) fn follows(&self, old: &Self, pages: Option<&super::pages::PageMap>) -> bool {
        self.id() == old.id()
            && self.kind == old.kind
            && match pages {
                Some(map) => {
                    map.slots().get(self.page_index as usize)
                        == Some(&super::pages::Slot::From(old.page_index))
                }
                None => self.page_index == old.page_index,
            }
    }

    fn uses_object_identity(&self) -> bool {
        matches!(self.kind, Kind::Note | Kind::TextMarkup | Kind::TextBox)
    }

    pub(crate) fn same_note_object(&self, other: &Entity, file: RecoveryFile) -> bool {
        let local =
            |e: &Entity| e.fields.contains_key("generatedName") || e.id().starts_with("pdf:");
        self.kind == other.kind
            && other.uses_object_identity()
            && self.page_index == other.page_index
            && self.identity.pdf_ref.is_some()
            && self.identity.pdf_ref == other.identity.pdf_ref
            && match file {
                RecoveryFile::Proven => true,
                RecoveryFile::Metadata => local(self) || local(other) || self.id() == other.id(),
                // A replacement can reuse both the name and the object number of a text box.
                RecoveryFile::Changed => {
                    self.kind != Kind::TextBox && !local(self) && self.id() == other.id()
                }
            }
    }

    fn id(&self) -> &str {
        &self.identity.id
    }

    fn record(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map,
            _ => unreachable!("an entity serializes to an object"),
        }
    }

    fn from_record(record: Map<String, Value>) -> Self {
        serde_json::from_value(Value::Object(record)).expect("a record of an entity")
    }

    /// The semantic field names whose value differs from `baseline`, a working entry of the same
    /// annotation (`semanticChangesSince`); every field when the working bytes hold none of it.
    pub fn changed_since(&self, baseline: Option<&SavedEntry>) -> Vec<String> {
        match baseline {
            Some(base) => base.snapshot.changed_fields(self),
            None => super::semantic::names(self.kind)
                .iter()
                .map(|key| (*key).to_owned())
                .collect(),
        }
    }

    fn entry(&self) -> SavedEntry {
        SavedEntry {
            snapshot: Arc::new(super::semantic::Snapshot::from_entity(self)),
        }
    }

    fn with_pdf_ref(mut self, pdf_ref: Option<String>) -> Self {
        self.identity.pdf_ref = pdf_ref;
        self
    }
}

/// What the saved file (or the working bytes) hold of one annotation.
#[derive(Clone, Debug)]
pub struct SavedEntry {
    snapshot: Arc<super::semantic::Snapshot>,
}

impl SavedEntry {
    fn kind(&self) -> Kind {
        self.snapshot.kind()
    }

    fn deleted(&self) -> bool {
        self.snapshot.deleted()
    }

    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.snapshot, &other.snapshot) || self.snapshot.matches(&other.snapshot)
    }

    fn matches_entity(&self, entity: &Entity) -> bool {
        self.snapshot.matches_entity(entity)
    }
}

/// One annotation's change: absent before a creation, absent after a removal.
#[derive(Clone, Debug)]
struct Change {
    id: String,
    before: Option<Entity>,
    after: Option<Entity>,
}

/// One history command: the changes one accepted edit made.
#[derive(Clone, Debug)]
pub struct AnnotationCommand {
    changes: Vec<Change>,
    pub ids: BTreeSet<String>,
    pub bytes: u64,
}

impl AnnotationCommand {
    /// Makes one command of this one and the one made after it. Returns the annotations of both.
    pub(super) fn join(&mut self, next: Self) -> BTreeSet<String> {
        let shared = self.ids.intersection(&next.ids).cloned().collect();
        self.changes.extend(next.changes);
        self.ids.extend(next.ids);
        self.bytes = estimate_changes(&self.changes);
        shared
    }

    /// Folds a single-entity follow-up edit for `id` into this command,
    /// preserving the original `before` snapshot so repeated Saves stay one Undo step.
    pub(super) fn coalesce_single(&mut self, id: &str, next: &Self) -> bool {
        if self.changes.len() != 1
            || self.changes[0].id != id
            || next.changes.len() != 1
            || next.changes[0].id != id
        {
            return false;
        }
        self.changes[0].after = next.changes[0].after.clone();
        self.bytes = estimate_changes(&self.changes);
        true
    }
}

impl AnnotationCommand {
    /// The changed annotations as an Undo or Redo leaves them, one it removes as it was.
    pub fn outcome(&self, undo: bool) -> impl Iterator<Item = &Entity> {
        self.changes.iter().filter_map(move |change| {
            let (from, to) = if undo {
                (&change.after, &change.before)
            } else {
                (&change.before, &change.after)
            };
            to.as_ref().or(from.as_ref())
        })
    }

    /// Names the image object the file has of a picture instead of holding the bytes it was placed with.
    pub fn refer_to(&mut self, images: &HashMap<String, Value>) {
        for change in &mut self.changes {
            let Some(image) = images.get(&change.id) else {
                continue;
            };
            for entity in [&mut change.before, &mut change.after]
                .into_iter()
                .flatten()
            {
                if entity.saved_object().is_none() {
                    entity.fields.insert("image".into(), image.clone());
                    entity.image_data = None;
                }
            }
        }
    }
}

/// The revisions one Save writes. Only the store that issued it can acknowledge it, once.
#[derive(Clone, Debug)]
pub struct Frontier {
    key: u64,
    pub token: Option<String>,
    revisions: Vec<(String, i64)>,
}

/// An object the writer reported for a saved annotation.
#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    pub annotation_id: String,
    pub pdf_ref: String,
}

#[derive(Debug, PartialEq)]
pub enum Error {
    Duplicate(String),
    NotNew,
    Unknown(String),
    Deleted(String),
    /// The document revision changed, or the frontier was already acknowledged or never issued here.
    Stale,
    UnexpectedBinding(String),
    ConflictingBinding(String),
    DuplicateParse(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Duplicate(id) => write!(f, "Duplicate AnnotationId {id}"),
            Self::NotNew => write!(
                f,
                "New annotations must start at revision 0 with persistedRevision -1"
            ),
            Self::Unknown(id) => write!(f, "Unknown annotation {id}"),
            Self::Deleted(id) => write!(f, "Annotation {id} is deleted"),
            Self::Stale => write!(
                f,
                "staleRevisionError: document revision changed or annotation save frontier lost its authority"
            ),
            Self::UnexpectedBinding(id) => {
                write!(f, "Unexpected persisted annotation identity {id}")
            }
            Self::ConflictingBinding(id) => {
                write!(f, "Conflicting persisted annotation identity for {id}")
            }
            Self::DuplicateParse(id) => write!(f, "Duplicate parsed AnnotationId {id}"),
        }
    }
}

/// What the last acknowledged save wrote for an entity an undo took out of the store.
#[derive(Clone, Debug)]
struct PersistenceIdentity {
    persisted_revision: i64,
    pdf_ref: Option<String>,
}

/// The live annotations by page, in store order. A view asks for those of its pages in every frame and at
/// every pointer move, and a book can hold thousands on the others.
#[derive(Default)]
struct LiveIndex {
    pages: HashMap<u32, Vec<Arc<Entity>>>,
    pictures: Vec<Arc<Entity>>,
}

#[derive(Debug, Default)]
pub struct Withdrawals {
    pub locked: bool,
    pub unmatched: bool,
}

/// Each view holds a copy of the store it paints, so the next edit copies the whole store: what an edit
/// leaves alone is shared, not copied.
#[derive(Clone, Default)]
pub struct AnnotationStore {
    /// Store order: replacing an entity keeps its place, removing and adding it again moves it last.
    order: Arc<Vec<String>>,
    entities: HashMap<String, Arc<Entity>>,
    /// Made when first asked for, and dropped by every change of the live entities.
    index: OnceLock<Arc<LiveIndex>>,
    saved: Arc<HashMap<String, SavedEntry>>,
    /// Semantic comparison can serialize every entity. It is stable until
    /// either the live entities or the published baseline changes.
    changed: OnceLock<bool>,
    /// What the working bytes hold: a refused publication can put edits there that the saved file lacks.
    working: Arc<HashMap<String, SavedEntry>>,
    frontiers: HashMap<u64, HashMap<String, SavedEntry>>,
    next_frontier: u64,
    /// Identities of entities a replay removed, so a redo of a saved creation restores the saved object.
    removed: HashMap<String, PersistenceIdentity>,
    /// The whole pictures, as a PNG or JPEG in base64, whose deletion was saved: the file shows them no
    /// more. Oldest first, within `MAX_KEPT_PICTURES`. A picture Undo restored holds its copy itself too;
    /// neither a deleted one nor a command does, so what goes from here is freed.
    kept_pictures: Vec<(String, Arc<str>)>,
    retained: HashMap<String, u32>,
    read_whole_document: bool,
    read_revision: Option<String>,
    /// Normalized `N G R` references of parent annotations whose reply thread
    /// contains a locked reply or unreadable reply `/F` flags in the PDF.
    locked_reply_refs: Arc<BTreeSet<String>>,
    /// Semantic field names a crash-recovery envelope marked changed per entity id;
    /// preserved against file-rounding adoption on the first import, then cleared.
    recovered_changes: HashMap<String, BTreeSet<String>>,
}

/// The live annotations of one side of a file entry (M18, M20): what Undo and Redo of its file entry swap,
/// as Electron's `snapshotState` and `exchangeState` do. The saved file's baseline, the Save frontiers and
/// what history retains are the document's, not a side's, and stay.
#[derive(Clone, Default)]
pub struct PageState {
    order: Arc<Vec<String>>,
    entities: HashMap<String, Arc<Entity>>,
    working: Arc<HashMap<String, SavedEntry>>,
    removed: HashMap<String, PersistenceIdentity>,
    read_revision: Option<String>,
    locked_reply_refs: Arc<BTreeSet<String>>,
}

impl PageState {
    /// About what the state takes in memory; the saved form of an annotation weighs as much as itself.
    pub fn memory(&self) -> u64 {
        const ENTITY: u64 = 512;
        self.entities
            .iter()
            .map(|(id, entity)| {
                let fields: u64 = entity
                    .fields
                    .iter()
                    .map(|(key, value)| ENTITY / 8 + key.len() as u64 + estimate(value, 0))
                    .sum();
                let copies = 1 + u64::from(self.working.contains_key(id));
                copies * (ENTITY + fields)
                    + entity
                        .image_data
                        .as_ref()
                        .map_or(0, |data| data.len() as u64)
            })
            .sum()
    }
}

fn rebase_identity(mut identity: Identity, pdf_ref: Option<String>) -> Identity {
    identity.pdf_ref = pdf_ref;
    identity
}

/// The TypeScript estimate of a command's retained bytes. Shared subobjects count once there; here each
/// side counts in full, so the estimate is an upper bound of the TypeScript one.
fn estimate(value: &Value, depth: u32) -> u64 {
    const OBJECT: u64 = 32;
    const SLOT: u64 = 8;
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => 8,
        Value::String(text) => 16 + text.encode_utf16().count() as u64 * 2,
        _ if depth >= 12 => OBJECT,
        Value::Array(items) => {
            OBJECT
                + items
                    .iter()
                    .map(|item| SLOT + estimate(item, depth + 1))
                    .sum::<u64>()
        }
        Value::Object(map) => {
            OBJECT
                + map
                    .iter()
                    .map(|(key, item)| {
                        SLOT + key.encode_utf16().count() as u64 * 2 + estimate(item, depth + 1)
                    })
                    .sum::<u64>()
        }
    }
}

fn estimate_changes(changes: &[Change]) -> u64 {
    let side = |entity: &Option<Entity>| {
        entity
            .as_ref()
            .map_or(Value::Null, |entity| Value::Object(entity.record()))
    };
    32 + changes
        .iter()
        .map(|change| {
            let record = serde_json::json!({
                "id": change.id,
                "before": side(&change.before),
                "after": side(&change.after),
            });
            estimate(&record, 0)
        })
        .sum::<u64>()
}

fn same_image_data(a: &Option<Arc<str>>, b: &Option<Arc<str>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
        (None, None) => true,
        _ => false,
    }
}

/// Undo and Redo replay only the fields the command changed; every other field keeps its live value.
fn replay_onto(live: Option<&Entity>, change: &Change, undo: bool) -> Option<Entity> {
    let target = if undo { &change.before } else { &change.after };
    let (Some(live), Some(_), Some(before), Some(after)) =
        (live, target, &change.before, &change.after)
    else {
        return target.clone();
    };
    let mut merged = live.record();
    let pair = [before.record(), after.record()];
    let captured = &pair[usize::from(!undo)];
    let keys: BTreeSet<&String> = pair.iter().flat_map(Map::keys).collect();
    for key in keys {
        if pair[0].get(key) == pair[1].get(key) {
            continue;
        }
        match captured.get(key) {
            Some(value) => {
                merged.insert(key.clone(), value.clone());
            }
            None => {
                merged.remove(key);
            }
        }
    }
    let mut replayed = Entity::from_record(merged);
    replayed.image_data = if same_image_data(&before.image_data, &after.image_data) {
        live.image_data.clone()
    } else if undo {
        before.image_data.clone()
    } else {
        after.image_data.clone()
    };
    replayed.detach_image_data();
    Some(replayed)
}

/// A re-read reads bytes that hold no unsaved edit: a field still at the working baseline takes the
/// parse, a field changed since keeps the edit.
fn merge_reread(current: &Entity, parsed: &Entity, base: Option<&SavedEntry>) -> Entity {
    let Some(base) = base.filter(|base| base.kind() == current.kind && parsed.kind == current.kind)
    else {
        return current.clone();
    };
    let mut unchanged = base.snapshot.unchanged_authored_fields(current);
    if current.kind == Kind::TextBox {
        if !unchanged.contains("rect") || !unchanged.contains("rotation") {
            unchanged.remove("rect");
            unchanged.remove("rotation");
        }
        unchanged.extend(["frame".to_owned(), "readOnly".to_owned()]);
    }
    if current.kind == Kind::TextMarkup
        && unchanged.contains("quadPoints")
        && parsed
            .fields
            .get("selectedText")
            .is_some_and(|text| text.as_str().is_some_and(|text| !text.is_empty()))
    {
        unchanged.insert("selectedText".into());
    }
    unchanged.extend(["replies".to_owned(), "recoveryData".to_owned()]);
    let image_unchanged = unchanged.contains("image");
    let mut merged = current.record();
    let read = parsed.record();
    for key in unchanged {
        match read.get(&key) {
            Some(value) => {
                merged.insert(key, value.clone());
            }
            None => {
                merged.remove(&key);
            }
        }
    }
    let mut merged = Entity::from_record(merged);
    merged.image_data = if image_unchanged {
        parsed.image_data.clone()
    } else {
        current.image_data.clone()
    };
    merged.detach_image_data();
    if merged.kind == Kind::TextBox
        && !super::semantic::Snapshot::from_entity(parsed).matches_label_paint(&merged, None)
    {
        merged.fields.remove("recoveryData");
    }
    merged
}

fn differs(entity: Option<&Entity>, saved: Option<&SavedEntry>) -> bool {
    let current = entity.filter(|entity| !entity.deleted);
    let held = saved.filter(|saved| !saved.deleted());
    match (current, held) {
        (None, None) => false,
        (Some(entity), Some(saved)) => !saved.matches_entity(entity),
        _ => true,
    }
}

impl AnnotationStore {
    /// Every entity in store order, tombstones included.
    pub fn list(&self) -> impl Iterator<Item = &Entity> {
        self.order.iter().map(|id| &*self.entities[id])
    }

    pub fn get(&self, id: &str) -> Option<&Entity> {
        self.entities.get(id).map(Arc::as_ref)
    }

    fn index(&self) -> &LiveIndex {
        self.index.get_or_init(|| {
            let mut index = LiveIndex::default();
            for id in self.order.iter() {
                let entity = &self.entities[id];
                if entity.deleted {
                    continue;
                }
                if entity.kind == Kind::PlacedImage {
                    index.pictures.push(entity.clone());
                }
                let page = index.pages.entry(entity.page_index).or_default();
                page.push(entity.clone());
            }
            Arc::new(index)
        })
    }

    /// The live entities of zero-based `page_index`, in store order.
    pub fn on_page(&self, page_index: u32) -> impl Iterator<Item = &Entity> {
        let page = self.index().pages.get(&page_index);
        page.into_iter().flatten().map(Arc::as_ref)
    }

    /// Every live picture, in store order.
    pub fn pictures(&self) -> impl Iterator<Item = &Entity> {
        self.index().pictures.iter().map(Arc::as_ref)
    }

    pub fn set_locked_reply_refs(&mut self, refs: BTreeSet<String>) {
        self.locked_reply_refs = Arc::new(
            refs.into_iter()
                .filter_map(|pdf_ref| super::plan::normalize_object_ref(Some(pdf_ref.as_str())))
                .collect(),
        );
    }

    pub fn has_locked_reply(&self, entity: &Entity) -> bool {
        super::plan::normalize_object_ref(entity.identity.pdf_ref.as_deref())
            .is_some_and(|pdf_ref| self.locked_reply_refs.contains(&pdf_ref))
    }

    pub(crate) fn holds_label_paint(
        &self,
        label: &Entity,
        rounding: Option<super::semantic::PageRounding>,
    ) -> bool {
        label.identity.pdf_ref.is_some()
            && self.working.get(label.id()).is_some_and(|entry| {
                !entry.deleted() && entry.snapshot.matches_label_paint(label, rounding)
            })
    }

    /// The entities whose revision the working bytes do not hold.
    pub fn dirty_entities(&self) -> impl Iterator<Item = &Entity> {
        self.list().filter(|entity| entity.is_dirty())
    }

    /// The annotations whose state the working bytes do not hold, each with the semantic fields that
    /// differ from them (`pendingChanges`): what a recovery draft records.
    pub fn pending_changes(&self) -> Vec<(&Entity, Vec<String>)> {
        self.list()
            .filter_map(|entity| {
                let working = self.working.get(entity.id());
                if !entity.is_dirty()
                    && working
                        .zip(self.saved.get(entity.id()))
                        .is_some_and(|(working, saved)| working.matches(saved))
                {
                    return None;
                }
                let holds_none = working.is_none_or(SavedEntry::deleted);
                let changed = if entity.deleted && holds_none {
                    Vec::new()
                } else {
                    entity.changed_since(working.filter(|_| !holds_none))
                };
                (entity.is_dirty() || !changed.is_empty()).then_some((entity, changed))
            })
            .collect()
    }

    /// Whether the live annotations differ from what the saved file holds; tombstones hold nothing.
    pub fn has_changes_since_saved_baseline(&self) -> bool {
        *self.changed.get_or_init(|| {
            // After an edit an unsaved entity gives the answer, so those are compared first.
            let differ = |unsaved: bool| {
                self.entities
                    .iter()
                    .filter(|(_, entity)| entity.is_dirty() == unsaved)
                    .any(|(id, entity)| differs(Some(entity), self.saved.get(id)))
            };
            differ(true)
                || differ(false)
                || self.saved.iter().any(|(id, saved)| {
                    !self.entities.contains_key(id) && differs(None, Some(saved))
                })
        })
    }

    fn set(&mut self, mut entity: Entity) {
        self.changed.take();
        self.index.take();
        let id = entity.identity.id.clone();
        if entity.deleted
            && (entity.saved_object().is_some() || !entity.is_dirty())
            && let Some(picture) = entity.image_data.take()
        {
            self.keep_picture(id.clone(), picture);
        }
        if self.entities.insert(id.clone(), Arc::new(entity)).is_none() {
            Arc::make_mut(&mut self.order).push(id);
        }
    }

    fn remove(&mut self, id: &str) -> bool {
        if self.entities.remove(id).is_some() {
            self.changed.take();
            self.index.take();
            Arc::make_mut(&mut self.order).retain(|other| other != id);
            true
        } else {
            false
        }
    }

    fn set_saved(&mut self, id: &str, entry: Option<SavedEntry>) {
        self.changed.take();
        let saved = Arc::make_mut(&mut self.saved);
        match entry {
            Some(entry) => saved.insert(id.to_owned(), entry),
            None => saved.remove(id),
        };
    }

    fn replace(&mut self, changes: Vec<Change>) {
        for change in changes {
            match change.after {
                Some(after) => self.set(after),
                None => {
                    self.remove(&change.id);
                }
            }
        }
    }

    fn tombstones(&self) -> Vec<String> {
        self.list()
            .filter(|entity| entity.deleted)
            .map(|entity| entity.id().to_owned())
            .collect()
    }

    /// Takes an entity from outside history, such as a recovered draft.
    pub fn import(&mut self, mut entity: Entity, preserve_saved_baseline: bool) {
        entity.detach_image_data();
        let update_saved = entity.persisted_revision >= 0 && !preserve_saved_baseline;
        let was_clean = update_saved && !self.has_changes_since_saved_baseline();
        if self
            .get(entity.id())
            .is_some_and(|current| current.revision > entity.revision)
        {
            return;
        }
        let entry = entity.entry();
        let id = entity.id().to_owned();
        self.set(entity);
        if update_saved {
            Arc::make_mut(&mut self.working).insert(id.clone(), entry.clone());
            if was_clean {
                self.set_saved(&id, Some(entry));
                self.adopt_current_as_saved();
            }
        }
    }

    /// While nothing differs from the saved file, makes it hold every tombstone and forget what the store
    /// no longer holds.
    fn adopt_current_as_saved(&mut self) {
        if self.has_changes_since_saved_baseline() {
            return;
        }
        for id in self.tombstones() {
            let entry = self.entities[&id].entry();
            self.set_saved(&id, Some(entry));
        }
        self.changed.take();
        Arc::make_mut(&mut self.saved).retain(|id, _| self.entities.contains_key(id));
    }

    /// A deleted annotation still waiting for its Save comes back under its id, bound to its object.
    pub fn create(&mut self, mut entity: Entity) -> Result<AnnotationCommand, Error> {
        let deleted = self.get(entity.id()).cloned();
        if deleted.as_ref().is_some_and(|live| !live.deleted) {
            return Err(Error::Duplicate(entity.id().to_owned()));
        }
        if entity.revision != 0 || entity.persisted_revision != -1 {
            return Err(Error::NotNew);
        }
        entity.detach_image_data();
        if let Some(deleted) = &deleted {
            entity.revision = deleted.revision + 1;
            entity = self
                .rebase(Some(entity), Some(deleted))
                .expect("a snapshot stays one");
        }
        Ok(self.commit(vec![Change {
            id: entity.id().to_owned(),
            before: deleted,
            after: Some(entity),
        }]))
    }

    /// Changes the kind's fields; identity and page are not fields.
    pub fn update(
        &mut self,
        id: &str,
        patch: Map<String, Value>,
        now: i64,
    ) -> Result<AnnotationCommand, Error> {
        self.change(id, now, |entity| entity.patch(patch))
    }

    pub fn delete(&mut self, id: &str, now: i64) -> Result<AnnotationCommand, Error> {
        self.change(id, now, |entity| entity.deleted = true)
    }

    /// Several entities changed as one undoable command: each gets its patch, and is deleted when asked.
    pub fn batch(
        &mut self,
        edits: Vec<(String, Map<String, Value>, bool)>,
        now: i64,
    ) -> Result<AnnotationCommand, Error> {
        let mut changes = Vec::with_capacity(edits.len());
        for (id, patch, delete) in edits {
            let before = self.get(&id).ok_or_else(|| Error::Unknown(id.clone()))?;
            if before.deleted {
                return Err(Error::Deleted(id));
            }
            let mut after = before.clone();
            after.patch(patch);
            after.deleted = delete;
            after.revision = before.revision + 1;
            after.fields.insert("modifiedAt".into(), now.into());
            changes.push(Change {
                id,
                before: Some(before.clone()),
                after: Some(after),
            });
        }
        Ok(self.commit(changes))
    }

    fn change(
        &mut self,
        id: &str,
        now: i64,
        edit: impl FnOnce(&mut Entity),
    ) -> Result<AnnotationCommand, Error> {
        let before = self.get(id).ok_or_else(|| Error::Unknown(id.to_owned()))?;
        if before.deleted {
            return Err(Error::Deleted(id.to_owned()));
        }
        let mut after = before.clone();
        edit(&mut after);
        after.revision = before.revision + 1;
        after.fields.insert("modifiedAt".into(), now.into());
        Ok(self.commit(vec![Change {
            id: id.to_owned(),
            before: Some(before.clone()),
            after: Some(after),
        }]))
    }

    fn commit(&mut self, mut changes: Vec<Change>) -> AnnotationCommand {
        let applied = changes
            .iter()
            .map(|change| Change {
                id: change.id.clone(),
                before: self.get(&change.id).cloned(),
                after: change.after.clone(),
            })
            .collect();
        self.apply(applied, false);
        let ids: BTreeSet<String> = changes.iter().map(|change| change.id.clone()).collect();
        self.retain(&ids);
        for change in &mut changes {
            for entity in [&mut change.before, &mut change.after]
                .into_iter()
                .flatten()
            {
                if entity.saved_object().is_some() {
                    entity.image_data = None;
                }
            }
        }
        AnnotationCommand {
            bytes: estimate_changes(&changes),
            changes,
            ids,
        }
    }

    /// Replays a command's intent onto the live entities.
    pub fn replay(&mut self, command: &AnnotationCommand, undo: bool) {
        let ordered: Vec<&Change> = if undo {
            command.changes.iter().rev().collect()
        } else {
            command.changes.iter().collect()
        };
        let changes = ordered
            .into_iter()
            .map(|change| {
                let live = self.get(&change.id);
                Change {
                    id: change.id.clone(),
                    before: live.cloned(),
                    after: replay_onto(live, change, undo),
                }
            })
            .collect();
        self.apply(changes, true);
    }

    fn apply(&mut self, changes: Vec<Change>, replay: bool) {
        let changes = if replay {
            self.rebase_replay(changes)
        } else {
            changes
        };
        let applied = changes
            .into_iter()
            .map(|change| {
                let Some(after) = change.after else {
                    return change;
                };
                let revision = if replay {
                    change
                        .before
                        .as_ref()
                        .map_or(-1, |before| before.revision)
                        .max(after.revision)
                        .max(after.persisted_revision)
                        + 1
                } else {
                    after.revision
                };
                // Clean means the working bytes hold it. After Undo across a Save the published file can
                // hold an edit those bytes lack. A read of bytes without a saved deletion's object leaves no
                // entry for it there.
                let written = (after.persisted_revision >= 0
                    || (after.deleted && after.identity.pdf_ref.is_none()))
                    && self
                        .working
                        .get(&change.id)
                        .or_else(|| self.saved.get(&change.id).filter(|saved| saved.deleted()))
                        .is_some_and(|held| held.matches_entity(&after));
                let mut next = Entity {
                    revision,
                    persisted_revision: if written {
                        revision
                    } else {
                        after.persisted_revision
                    },
                    ..after
                };
                if !self.entities.contains_key(&change.id) && self.read_whole_document {
                    next.identity.pdf_ref = None;
                    next.persisted_revision = -1;
                }
                Change {
                    after: Some(next),
                    ..change
                }
            })
            .collect();
        self.replace(applied);
    }

    /// Puts the persistence identity of record on each replayed snapshot: history holds clones taken
    /// before a save acknowledged them, and must not bring back their persistence state.
    fn rebase_replay(&mut self, changes: Vec<Change>) -> Vec<Change> {
        changes
            .into_iter()
            .map(|change| {
                let live = self.get(&change.id).cloned();
                let after = self.rebase(change.after, live.as_ref());
                match &after {
                    Some(_) => {
                        self.removed.remove(&change.id);
                    }
                    None => {
                        if let Some(persisted) = self.identity_of(&change.id, live.as_ref())
                            && (persisted.persisted_revision >= 0 || persisted.pdf_ref.is_some())
                        {
                            self.removed.insert(change.id.clone(), persisted);
                        }
                    }
                }
                Change { after, ..change }
            })
            .collect()
    }

    fn rebase(&self, snapshot: Option<Entity>, live: Option<&Entity>) -> Option<Entity> {
        let Some(snapshot) = snapshot else {
            // A creation may also be on its way to disk. Keep its inverse
            // until the writer can bind the newly created object. Otherwise
            // Undo in a linked view loses both the binding and the deletion.
            return live
                .filter(|live| {
                    !live.deleted
                        && (live.persisted_revision >= 0
                            || live.identity.pdf_ref.is_some()
                            || self.frontiers.values().any(|saved| {
                                saved.get(live.id()).is_some_and(|entry| !entry.deleted())
                            }))
                })
                .map(|live| Entity {
                    deleted: true,
                    ..live.clone()
                });
        };
        let image_data = snapshot.image_data.clone().or_else(|| {
            if snapshot.deleted {
                return None;
            }
            let mut kept = self.kept_pictures.iter();
            kept.find(|(id, _)| id == snapshot.id())
                .map(|(_, picture)| picture.clone())
        });
        let snapshot = Entity {
            image_data,
            ..snapshot
        };
        let Some(persisted) = self.identity_of(snapshot.id(), live) else {
            return Some(snapshot);
        };
        // Undoing a saved delete restores a live transient: the retired revision never makes it clean.
        let restored_after_saved_delete = live.is_some_and(|live| {
            live.deleted
                && !snapshot.deleted
                && live.persisted_revision >= 0
                && live.identity.pdf_ref.is_none()
        });
        Some(Entity {
            persisted_revision: if restored_after_saved_delete {
                -1
            } else {
                persisted.persisted_revision
            },
            identity: rebase_identity(snapshot.identity.clone(), persisted.pdf_ref),
            ..snapshot
        })
    }

    fn identity_of(&self, id: &str, live: Option<&Entity>) -> Option<PersistenceIdentity> {
        match live {
            Some(live) => Some(PersistenceIdentity {
                persisted_revision: live.persisted_revision,
                pdf_ref: live.identity.pdf_ref.clone(),
            }),
            None => self.removed.get(id).cloned(),
        }
    }

    /// Takes the pictures whose deletion a Save has just settled.
    pub fn keep_pictures(&mut self, pictures: Vec<(String, Arc<str>)>) {
        for (id, picture) in pictures {
            if self.entities.contains_key(&id) {
                self.keep_picture(id, picture);
            }
        }
    }

    /// Keeps the copy of one deleted picture as the newest. Above the limit the oldest go.
    fn keep_picture(&mut self, id: String, picture: Arc<str>) {
        self.kept_pictures.retain(|(kept, _)| *kept != id);
        self.kept_pictures.push((id, picture));
        let mut size = self
            .kept_pictures
            .iter()
            .map(|(_, picture)| picture.len())
            .sum::<usize>();
        self.kept_pictures.retain(|(_, picture)| {
            let over = size > MAX_KEPT_PICTURES;
            if over {
                size -= picture.len();
            }
            !over
        });
    }

    /// The pictures whose deletion is saved: those nothing can bring back, as they were never read from the
    /// file and their copy went, and the image objects of those the file had.
    pub fn deleted_pictures(&self) -> (BTreeSet<String>, HashMap<String, Value>) {
        let mut gone = BTreeSet::new();
        let mut images = HashMap::new();
        for (id, entity) in &self.entities {
            if entity.kind != Kind::PlacedImage || !entity.deleted || entity.is_dirty() {
                continue;
            }
            if entity.saved_object().is_some() {
                images.insert(id.clone(), entity.fields["image"].clone());
            } else if !self.kept_pictures.iter().any(|(kept, _)| kept == id) {
                gone.insert(id.clone());
            }
        }
        (gone, images)
    }

    fn retain(&mut self, ids: &BTreeSet<String>) {
        for id in ids {
            *self.retained.entry(id.clone()).or_default() += 1;
        }
    }

    /// A command left history: its targets are released, and a saved deletion nothing can restore goes.
    pub fn release(&mut self, ids: &BTreeSet<String>) {
        for id in ids {
            if let Some(count) = self.retained.get_mut(id) {
                *count -= 1;
                if *count == 0 {
                    self.retained.remove(id);
                }
            }
        }
        self.prune_unretained_saved_deletions();
    }

    fn prune_unretained_saved_deletions(&mut self) {
        for id in self.tombstones() {
            if self.entities[&id].is_dirty() || self.retained.contains_key(&id) {
                continue;
            }
            self.remove(&id);
            Arc::make_mut(&mut self.saved).remove(&id);
            Arc::make_mut(&mut self.working).remove(&id);
            self.removed.remove(&id);
            self.kept_pictures.retain(|(kept, _)| *kept != id);
        }
    }

    /// Freezes what this Save writes, against the byte revision `token` names.
    pub fn begin_save(&mut self, token: Option<String>) -> Frontier {
        let entities: Vec<&Entity> = self.list().collect();
        let frontier = Frontier {
            key: self.next_frontier,
            token,
            revisions: entities
                .iter()
                .map(|entity| (entity.id().to_owned(), entity.revision))
                .collect(),
        };
        let saved = entities
            .iter()
            .map(|entity| (entity.id().to_owned(), entity.entry()))
            .collect();
        self.frontiers.insert(self.next_frontier, saved);
        self.next_frontier += 1;
        frontier
    }

    /// Whether a Save froze a frontier that has not settled.
    pub fn saving(&self) -> bool {
        !self.frontiers.is_empty()
    }

    /// Takes over the running Saves of `current`, the store this one replaces. A change prepared
    /// before a Save froze its revisions does not know that Save, which must still settle here.
    pub fn keep_saves_of(&mut self, current: &Self) {
        for (key, saved) in &current.frontiers {
            self.frontiers.entry(*key).or_insert_with(|| saved.clone());
        }
        self.next_frontier = self.next_frontier.max(current.next_frontier);
    }

    /// The writer refused this save before it produced any working bytes.
    pub fn abandon(&mut self, frontier: Frontier) {
        self.frontiers.remove(&frontier.key);
    }

    /// Marks exactly the frontier's revisions persisted and binds the reported objects. With
    /// `preserve_saved_baseline` only the working bytes hold them: a refused publication after the
    /// working commit (S2a), so the document stays changed until a Save or Save As publishes it.
    pub fn mark_persisted(
        &mut self,
        frontier: &Frontier,
        bindings: &[Binding],
        token: Option<&str>,
        preserve_saved_baseline: bool,
    ) -> Result<(), Error> {
        if !self.frontiers.contains_key(&frontier.key) || frontier.token.as_deref() != token {
            return Err(Error::Stale);
        }
        let mut alias: HashMap<&str, Option<&str>> = HashMap::new();
        for (id, _) in &frontier.revisions {
            if self.entities.contains_key(id) {
                let existing = alias.get(id.as_str()).copied();
                alias.insert(
                    id,
                    match existing {
                        Some(other) if other != Some(id.as_str()) => None,
                        _ => Some(id),
                    },
                );
            }
        }
        let mut bound: HashMap<String, String> = HashMap::new();
        let mut refs = BTreeSet::new();
        for binding in bindings {
            let external = binding.annotation_id.trim();
            let Some(Some(id)) = alias.get(external).copied() else {
                return Err(Error::UnexpectedBinding(binding.annotation_id.clone()));
            };
            let pdf_ref = binding.pdf_ref.trim();
            if pdf_ref.is_empty() || bound.contains_key(id) || !refs.insert(pdf_ref.to_owned()) {
                return Err(Error::ConflictingBinding(external.to_owned()));
            }
            bound.insert(id.to_owned(), pdf_ref.to_owned());
        }
        let saved = self.frontiers.remove(&frontier.key).unwrap();
        let mut updates = Vec::new();
        for (id, revision) in &frontier.revisions {
            let Some(entity) = self.entities.get(id).map(Arc::as_ref) else {
                continue;
            };
            let pdf_ref = if saved.get(id).is_some_and(SavedEntry::deleted) {
                None
            } else {
                bound
                    .get(id)
                    .cloned()
                    .or_else(|| entity.identity.pdf_ref.clone())
            };
            if entity.persisted_revision == *revision && entity.identity.pdf_ref == pdf_ref {
                continue;
            }
            if let Some(new_ref) = bound.get(id)
                && let Some(old_ref) =
                    super::plan::normalize_object_ref(entity.identity.pdf_ref.as_deref())
                && let Some(normalized_new) = super::plan::normalize_object_ref(Some(new_ref))
                && old_ref != normalized_new
                && self.locked_reply_refs.contains(&old_ref)
            {
                let refs = Arc::make_mut(&mut self.locked_reply_refs);
                refs.remove(&old_ref);
                refs.insert(normalized_new);
            }
            updates.push(Entity {
                persisted_revision: *revision,
                ..entity.clone().with_pdf_ref(pdf_ref)
            });
        }
        for entity in updates {
            self.set(entity);
        }
        for (id, entry) in &saved {
            Arc::make_mut(&mut self.working).insert(id.clone(), entry.clone());
        }
        if !preserve_saved_baseline {
            // The published file holds exactly this frontier. An entry for anything else, such as an
            // annotation a page operation's read replaced or dropped, describes bytes that are gone.
            self.changed.take();
            Arc::make_mut(&mut self.saved).retain(|id, _| saved.contains_key(id));
            for (id, entry) in saved {
                self.set_saved(&id, Some(entry));
            }
        }
        for (id, _) in &frontier.revisions {
            self.removed.remove(id);
        }
        self.prune_unretained_saved_deletions();
        Ok(())
    }

    /// M18: a page operation's result becomes the live state. Every edit was written into its bytes
    /// before the operation, so the read of those bytes, `parsed`, is every live annotation, each on the
    /// page and in the geometry the result gives it, and none unsaved against them. An annotation on a
    /// removed page is not in the read and leaves. Returns the state before, which Undo swaps back.
    pub fn take_pages(
        &mut self,
        parsed: Vec<Entity>,
        read_revision: Option<String>,
        pages: &[PageBox],
        map: &super::pages::PageMap,
    ) -> Result<PageState, Error> {
        let mut next = PageState {
            read_revision,
            ..PageState::default()
        };
        for mut entity in parsed {
            entity.detach_image_data();
            let id = entity.id().to_owned();
            if let Some(live) = self
                .entities
                .get(&id)
                .filter(|live| !live.deleted && entity.follows(live, Some(map)))
            {
                let rounding = pages
                    .get(entity.page_index as usize)
                    .copied()
                    .map(super::semantic::PageRounding::for_page);
                entity = super::semantic::preserve_authored_fields(live, &entity, rounding);
            }
            // Revisions only grow, so a Save frontier taken before can never claim the new state.
            let revision = self.entities.get(&id).map_or(0, |live| live.revision + 1);
            let entity = Entity {
                revision,
                persisted_revision: revision,
                deleted: false,
                ..entity
            };
            Arc::make_mut(&mut next.working).insert(id.clone(), entity.entry());
            if next.entities.insert(id.clone(), Arc::new(entity)).is_some() {
                return Err(Error::DuplicateParse(id));
            }
            Arc::make_mut(&mut next.order).push(id);
        }
        self.exchange(&mut next);
        self.read_whole_document = true;
        Ok(next)
    }

    /// A copy of the live state: the side before new bytes that keep it.
    pub fn side(&self) -> PageState {
        PageState {
            order: self.order.clone(),
            entities: self.entities.clone(),
            working: self.working.clone(),
            removed: self.removed.clone(),
            read_revision: self.read_revision.clone(),
            locked_reply_refs: self.locked_reply_refs.clone(),
        }
    }

    /// Swaps the live state with `other`: one side of a file entry for the other.
    pub fn exchange(&mut self, other: &mut PageState) {
        self.changed.take();
        self.index.take();
        std::mem::swap(&mut self.order, &mut other.order);
        std::mem::swap(&mut self.entities, &mut other.entities);
        std::mem::swap(&mut self.working, &mut other.working);
        std::mem::swap(&mut self.removed, &mut other.removed);
        std::mem::swap(&mut self.read_revision, &mut other.read_revision);
        std::mem::swap(&mut self.locked_reply_refs, &mut other.locked_reply_refs);
    }

    /// Records which semantic fields a crash-recovery envelope named as changed per entity id.
    pub fn set_recovered_changes(&mut self, changes: HashMap<String, BTreeSet<String>>) {
        self.recovered_changes = changes;
    }

    /// Applies one read of the whole document as one transaction. Parsed entities are the saved baseline
    /// (with `preserve_saved_baseline`, only the working bytes'). A dirty entity or tombstone takes the
    /// parsed object reference and merges field by field. Returns the ids the read removed, whose
    /// commands the caller forgets.
    ///
    /// At this file border, `pages` supplies each page's PDF rounding:
    /// - Normal re-read (`!recovering`, Border 1): parsed numeric fields within the page's rounding
    ///   keep memory's authored numbers in both the live entity and the baselines.
    /// - Crash recovery (`recovering`, Border 2): the file is the truth, so envelope numeric fields
    ///   within the page's rounding adopt the file's numbers.
    ///
    /// When a page box is absent, numeric comparisons stay exact ("different", never "same").
    pub fn replace_from_document(
        &mut self,
        parsed: Vec<Entity>,
        preserve_saved_baseline: bool,
        read_revision: Option<String>,
        pages: &[PageBox],
        recovery: Option<RecoveryFile>,
    ) -> Result<(BTreeSet<String>, Withdrawals), Error> {
        let recovering = recovery.is_some();
        let file = recovery.unwrap_or(RecoveryFile::Proven);
        let mut withdrawn = Withdrawals::default();
        let rounding_for = |page_index: u32| {
            pages
                .get(page_index as usize)
                .copied()
                .map(super::semantic::PageRounding::for_page)
        };
        let recovered_changes = if recovering {
            std::mem::take(&mut self.recovered_changes)
        } else {
            HashMap::new()
        };
        let scoped = self.order.clone();
        // Keep the parse order for insertion and use the index only for lookups.
        let mut indices = HashMap::with_capacity(parsed.len());
        let mut reconcile_buckets: Option<
            HashMap<super::semantic::ReconcileKey, BTreeSet<String>>,
        > = None;
        let mut parsed_by_id: Vec<(String, Entity)> = Vec::with_capacity(parsed.len());
        // /NM is page-local. After a saved deletion its name can pass to a
        // different annotation while Undo still owns the original history id.
        let needs_object = |e: &Entity| {
            e.uses_object_identity()
                && (recovering
                    || e.kind == Kind::TextMarkup
                    || (e.is_dirty() && e.identity.pdf_ref.is_none()))
        };
        let mut parsed = parsed.into_iter();
        while let Some(mut entity) = parsed.next() {
            entity.detach_image_data();
            let mut id = entity.id().to_owned();
            let named = self.get(&id);
            if !scoped.is_empty()
                && named
                    .is_none_or(|e| e.uses_object_identity() && !entity.same_note_object(e, file))
            {
                let by_reference = entity.identity.pdf_ref.as_deref().and_then(|pdf_ref| {
                    let pdf_ref = pdf_ref.trim();
                    (!pdf_ref.is_empty())
                        .then(|| {
                            self.list().find(|current| {
                                (!current.deleted || (recovering && current.uses_object_identity()))
                                    && (!needs_object(current)
                                        || entity.same_note_object(current, file))
                                    && !indices.contains_key(current.id())
                                    && current.identity.pdf_ref.as_deref() == Some(pdf_ref)
                            })
                        })
                        .flatten()
                        .map(|current| current.id().to_owned())
                });
                let matched = by_reference.or_else(|| {
                    if let Some(current) = named.filter(|e| !needs_object(e)) {
                        return Some(current.id().to_owned());
                    }
                    let buckets = reconcile_buckets.get_or_insert_with(|| {
                        let mut buckets: HashMap<super::semantic::ReconcileKey, BTreeSet<String>> =
                            HashMap::new();
                        for id in scoped.iter() {
                            let current = &self.entities[id];
                            // A shape drawn while opening belongs to its own
                            // command, even if the PDF has the same geometry.
                            let new_stroke =
                                !self.read_whole_document && self.retained.contains_key(id);
                            let rebind_shape = current.kind == Kind::Shape && !new_stroke;
                            if current.deleted
                                || needs_object(current)
                                || indices.contains_key(id)
                                || (current.persisted_revision < 0 && !rebind_shape)
                            {
                                continue;
                            }
                            buckets
                                .entry(super::semantic::reconcile_key(current))
                                .or_default()
                                .insert(id.clone());
                        }
                        buckets
                    });
                    let rounding = rounding_for(entity.page_index);
                    let mut matches = buckets
                        .get(&super::semantic::reconcile_key(&entity))?
                        .iter()
                        .filter(|candidate| {
                            !indices.contains_key(candidate.as_str())
                                && super::semantic::same_entity_within(
                                    &self.entities[*candidate],
                                    &entity,
                                    rounding,
                                )
                        });
                    let first = matches.next()?;
                    matches.next().is_none().then(|| first.clone())
                });
                if let Some(matched) = matched {
                    id = matched;
                } else if named.is_some() {
                    // Reserve names of later file entries too.
                    let mut suffix = parsed_by_id.len();
                    loop {
                        id = format!("pdf:{}:{suffix}", entity.page_index);
                        if !self.entities.contains_key(&id)
                            && !indices.contains_key(&id)
                            && !parsed.as_slice().iter().any(|other| other.id() == id)
                        {
                            break;
                        }
                        suffix += 1;
                    }
                }
                entity.identity.id.clone_from(&id);
            }
            if indices.insert(id.clone(), parsed_by_id.len()).is_some() {
                return Err(Error::DuplicateParse(id));
            }
            parsed_by_id.push((id, entity));
        }
        let parsed_of = |id: &str| indices.get(id).map(|&i| &parsed_by_id[i].1);
        let mut working: HashMap<_, _> = parsed_by_id
            .iter()
            .map(|(id, entity)| (id.clone(), entity.entry()))
            .collect();

        let mut next: Vec<Entity> = Vec::new();
        let mut next_saved: Vec<(String, Option<SavedEntry>)> = self
            .saved
            .keys()
            .filter(|id| !self.entities.contains_key(*id))
            .map(|id| (id.clone(), None))
            .collect();
        let mut forgotten = BTreeSet::new();
        for id in scoped.iter() {
            let mut current: &Entity = &self.entities[id];
            let parsed = parsed_of(id);
            // Withdraw only the forbidden deletion. Other edits still reconcile below.
            let mut kept;
            if recovering
                && current.deleted
                && current.is_dirty()
                && parsed.map_or(current.uses_object_identity(), |e| self.has_locked_reply(e))
            {
                withdrawn.locked |= parsed.is_some();
                withdrawn.unmatched |= parsed.is_none();
                let changes = recovered_changes.get(id);
                if changes.is_some_and(|keys| keys.len() == 1 && keys.contains("deleted")) {
                    let Some(file) = parsed else {
                        forgotten.insert(id.clone());
                        next_saved.push((id.clone(), None));
                        continue;
                    };
                    current = file;
                } else {
                    kept = current.clone();
                    kept.deleted = false;
                    current = &kept;
                }
            }
            let saved = self.saved.get(id).cloned();
            let rounding = parsed
                .filter(|parsed| parsed.page_index == current.page_index)
                .and_then(|parsed| rounding_for(parsed.page_index));

            // Border 1 (!recovering): keep authored numbers where the file only rounded them.
            let effective_parsed = parsed.map(|parsed| {
                if recovering {
                    parsed.clone()
                } else if !current.is_dirty() {
                    super::semantic::preserve_authored_fields(current, parsed, rounding)
                } else if let Some(base) = self
                    .working
                    .get(id)
                    .filter(|base| base.kind() == current.kind && parsed.kind == current.kind)
                {
                    let unchanged = base.snapshot.unchanged_authored_fields(current);
                    super::semantic::preserve_authored_fields_matching(
                        current,
                        parsed,
                        rounding,
                        |key| unchanged.contains(key),
                    )
                } else {
                    parsed.clone()
                }
            });
            if !recovering && let Some(parsed) = parsed {
                let working_entry = match self.working.get(id) {
                    Some(prev) => SavedEntry {
                        snapshot: Arc::new(prev.snapshot.preserve_within(parsed, rounding)),
                    },
                    None => effective_parsed.as_ref().unwrap().entry(),
                };
                working.insert(id.clone(), working_entry);
            }

            if preserve_saved_baseline {
                let reconciled = match (&effective_parsed, parsed) {
                    (None, _) => current.clone(),
                    (Some(_), Some(parsed)) if recovering => {
                        if current.deleted {
                            current.clone()
                        } else {
                            let changed = recovered_changes.get(id);
                            super::semantic::adopt_file_fields_matching(
                                current,
                                parsed,
                                rounding,
                                |key| !changed.is_some_and(|fields| fields.contains(key)),
                            )
                        }
                    }
                    (Some(effective), _) if !current.deleted && !current.is_dirty() => Entity {
                        revision: current.revision,
                        ..effective.clone()
                    },
                    (Some(effective), _) => merge_reread(current, effective, self.working.get(id)),
                };
                let represented = effective_parsed
                    .as_ref()
                    .is_some_and(|effective| super::semantic::same_entity(effective, &reconciled));
                let keeps_saved_delete = parsed.is_none()
                    && current.deleted
                    && saved.as_ref().is_some_and(SavedEntry::deleted);
                next.push(Entity {
                    identity: rebase_identity(
                        current.identity.clone(),
                        parsed.and_then(|parsed| parsed.identity.pdf_ref.clone()),
                    ),
                    persisted_revision: if represented || keeps_saved_delete {
                        current.revision
                    } else {
                        -1
                    },
                    ..reconciled
                });
                next_saved.push((id.clone(), saved));
                continue;
            }
            let Some(parsed) = parsed else {
                // A committed deletion is absent from the parse by design; its command target stays.
                if current.deleted
                    && current.persisted_revision >= 0
                    && !current.is_dirty()
                    && self.retained.contains_key(id)
                {
                    next_saved.push((id.clone(), Some(current.entry())));
                    next.push(current.clone());
                    continue;
                }
                let materialized_local_shape_tombstone = current.kind == Kind::Shape
                    && current.deleted
                    && current.identity.pdf_ref.is_none()
                    && current.materialized;
                if current.is_dirty() && !materialized_local_shape_tombstone {
                    let mut pending = current.clone();
                    if recovering && current.uses_object_identity() {
                        pending.identity.pdf_ref = None;
                        pending.persisted_revision = -1;
                    }
                    next.push(pending);
                    next_saved.push((id.clone(), saved));
                } else {
                    forgotten.insert(id.clone());
                    next_saved.push((id.clone(), None));
                }
                continue;
            };
            let effective = effective_parsed.unwrap();
            let saved_entry = if recovering {
                working[id].clone()
            } else {
                match &saved {
                    Some(prev) => SavedEntry {
                        snapshot: Arc::new(prev.snapshot.preserve_within(parsed, rounding)),
                    },
                    None => working[id].clone(),
                }
            };
            if current.is_dirty() {
                if recovering {
                    let reconciled = if current.deleted {
                        current.clone()
                    } else {
                        let changed = recovered_changes.get(id);
                        super::semantic::adopt_file_fields_matching(
                            current,
                            parsed,
                            rounding,
                            |key| !changed.is_some_and(|fields| fields.contains(key)),
                        )
                    };
                    let persisted_revision = if !reconciled.deleted
                        && super::semantic::same_entity(parsed, &reconciled)
                    {
                        current.revision
                    } else {
                        reconciled.persisted_revision
                    };
                    next.push(Entity {
                        persisted_revision,
                        ..reconciled.with_pdf_ref(parsed.identity.pdf_ref.clone())
                    });
                } else {
                    let merged = merge_reread(current, &effective, self.working.get(id));
                    next.push(merged.with_pdf_ref(parsed.identity.pdf_ref.clone()));
                }
            } else {
                next.push(Entity {
                    identity: Identity {
                        id: id.clone(),
                        ..effective.identity.clone()
                    },
                    revision: current.revision,
                    persisted_revision: current.revision,
                    ..effective
                });
            }
            next_saved.push((id.clone(), Some(saved_entry)));
        }
        for (id, parsed) in parsed_by_id {
            if self.entities.contains_key(&id) {
                continue;
            }
            if preserve_saved_baseline && self.retained.contains_key(&id) {
                // A creation undone out of the store stays absent even if an older checkpoint holds it.
                next.push(Entity {
                    deleted: true,
                    revision: 1,
                    persisted_revision: 0,
                    ..parsed
                });
                next_saved.push((id.clone(), self.saved.get(&id).cloned()));
                continue;
            }
            let inserted = Entity {
                revision: 0,
                persisted_revision: 0,
                deleted: false,
                ..parsed
            };
            let entry = &working[&id];
            next_saved.push((
                id,
                Some(if entry.deleted() {
                    inserted.entry()
                } else {
                    entry.clone()
                }),
            ));
            next.push(inserted);
        }

        for id in &forgotten {
            self.remove(id);
            self.removed.remove(id);
        }
        for entity in next {
            self.set(entity);
        }
        for (id, entry) in next_saved {
            self.set_saved(&id, entry);
        }
        self.working = Arc::new(working);
        if preserve_saved_baseline {
            self.removed.clear();
        }
        self.read_whole_document = true;
        self.read_revision = read_revision;
        Ok((forgotten, withdrawn))
    }
}
