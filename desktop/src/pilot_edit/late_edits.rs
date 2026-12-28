//! Recovered work no open editor can show: the further notes the predecessor had open, and a draft
//! captured over an earlier read than the bytes. Each waits for the read of the bytes and then joins the
//! history as ordinary commands, so Undo takes it back.
//!
//! Since the earlier read a page may have moved, turned or gone, and a page operation gives objects new
//! numbers. A change then goes only onto the annotation it is proven to be made on. The record does not
//! give the size and rotation of its pages, so no place from it counts: moves and new annotations stay in
//! the kept copy of the draft, which the reader is told of, with whatever else is not proven.
use super::{Entity, Error, Kind, NoteDraft, NoteDrafts, PilotEdit, entity, recovery::held};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Where an annotation stands on its page, in the frame of the page as it was read.
const PLACE: [&str; 6] = [
    "rect",
    "position",
    "quadPoints",
    "points",
    "strokes",
    "rotation",
];

#[derive(Clone)]
pub(super) struct LateEdit {
    /// The annotation without the patches.
    base: Entity,
    patches: Vec<Map<String, Value>>,
    removes: bool,
    earlier: Option<Earlier>,
}

/// What a draft of an earlier read tells of one annotation.
#[derive(Clone, Default)]
pub(super) struct Earlier {
    pub changed: BTreeSet<String>,
    /// Digests of what the bytes held of the changed fields.
    pub held: BTreeMap<String, String>,
}

impl LateEdit {
    /// The text and style of an open editor; `None` when it holds nothing.
    pub(super) fn of_note(note: NoteDraft) -> Option<Self> {
        let mut base = Arc::unwrap_or_clone(note.base);
        base.deleted = false;
        let mut patch = note.style;
        patch.retain(|key, _| !note.recovered_style_keys.contains(key));
        let label = base.kind == Kind::TextBox;
        if !label || !note.text.trim().is_empty() {
            let key = if label { "text" } else { "contents" };
            patch.insert(key.into(), json!(note.text));
        } else if !note.existing {
            return None;
        }
        if !note.existing {
            base.fields.extend(std::mem::take(&mut patch));
        }
        Some(Self {
            base,
            patches: vec![patch],
            removes: false,
            earlier: None,
        })
    }

    /// The changed fields of an entity captured over an earlier read, then its open editor.
    pub(super) fn of_earlier(entity: Entity, earlier: Earlier, note: Option<NoteDraft>) -> Self {
        // The raster of an image stays with its annotation, outside the fields. A new annotation holds
        // every field already.
        let fields = entity
            .fields
            .iter()
            .filter(|(key, _)| entity.identity.pdf_ref.is_some() && earlier.changed.contains(*key))
            .filter(|(key, _)| *key != "image")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let editor = note.and_then(Self::of_note);
        Self {
            removes: entity.deleted,
            base: entity,
            patches: std::iter::once(fields)
                .chain(editor.into_iter().flat_map(|editor| editor.patches))
                .collect(),
            earlier: Some(earlier),
        }
    }

    pub(super) fn made_on(mut self, earlier: Earlier) -> Self {
        self.earlier = Some(earlier);
        self
    }

    /// The page the edit was made on, by the read it was made over.
    pub(super) fn page_index(&self) -> u32 {
        self.base.page_index
    }

    fn names(&self, held: &Entity) -> bool {
        let (mine, own) = (&self.base.identity, &held.identity);
        mine.id == own.id || (mine.pdf_ref.is_some() && mine.pdf_ref == own.pdf_ref)
    }

    /// Whether `held` can be the annotation the edit was made on, whatever its name and page.
    fn fits(&self, earlier: &Earlier, held: &Entity) -> bool {
        held.kind == self.base.kind
            && held::fields(held).all(|name| {
                let now = held::canonical(held, name);
                if earlier.changed.contains(name) {
                    earlier.held.get(name) == Some(&held::digest(&now))
                } else {
                    held::canonical(&self.base, name) == now
                }
            })
    }
}

impl super::recovery::Recovered {
    /// A FreeText write without an object still updates a box by PDF name. On replacement,
    /// give the pending box and every editor on it one new name before rebuilding history.
    pub(super) fn separate_labels(&mut self) {
        let mut names = BTreeMap::new();
        let mut separate = |entity: &mut Entity| {
            if entity.kind == Kind::TextBox && !entity.deleted {
                let old = &mut entity.identity.id;
                old.clone_from(names.entry(old.clone()).or_insert_with(super::unique_name));
                entity.identity.pdf_ref = None;
                entity.persisted_revision = -1;
            }
        };
        for entity in &mut self.entities {
            separate(entity);
        }
        for (_, note) in &mut self.notes.0 {
            separate(Arc::make_mut(&mut note.base));
        }
        for edit in &mut self.late {
            if edit.earlier.is_none() {
                separate(&mut edit.base);
            }
        }
        for (old, new) in names {
            if let Some(fields) = self.changed_fields.remove(&old) {
                self.changed_fields.insert(new, fields);
            }
        }
    }
}

impl PilotEdit {
    /// Keep every orphan card and at most one inline label on the fallback tab.
    pub(crate) fn seat_notes(&mut self, notes: &mut NoteDrafts, tab: &str, owners: &[&String]) {
        // An owned label has priority over an orphan, without moving the cards around it.
        let mut has_label = notes.for_tab(tab).any(|n| !n.sticky_note());
        for (owner, note) in std::mem::take(&mut notes.0) {
            if owner == tab || owners.contains(&&owner) {
                notes.0.push((owner, note));
            } else if has_label && !note.sticky_note() {
                self.late.extend(LateEdit::of_note(note));
            } else {
                has_label |= !note.sticky_note();
                notes.0.push((tab.to_owned(), note));
            }
        }
    }

    /// Applies what waited for the read of the bytes, in order.
    pub(super) fn apply_late_edits(&mut self) {
        let late = std::mem::take(&mut self.late);
        // All of them first, as an applied edit changes what the next one is compared with.
        let targets: Vec<Option<String>> = late.iter().map(|edit| self.proven(edit)).collect();
        let mut failed = false;
        for (edit, target) in late.into_iter().zip(targets) {
            if let Err(error) = self.apply_late(edit, target) {
                stderr_line!("evb-viewer-next: an unsaved change could not be replayed: {error}");
                failed = true;
            }
        }
        // The next edit replaces the stored draft.
        if failed && let Err(error) = self.document.keep_draft_copy() {
            stderr_line!("evb-viewer-next: the unsaved changes cannot be kept: {error}");
        }
    }

    /// The annotation of the edit's name, if it is the only one that can be the one the edit was made on.
    /// The name alone is no proof: a page operation can give it to a twin.
    fn proven(&self, edit: &LateEdit) -> Option<String> {
        let earlier = edit.earlier.as_ref()?;
        let mut fitting = self.live().filter(|held| edit.fits(earlier, held));
        let held = fitting.next()?;
        (fitting.next().is_none() && edit.names(held)).then(|| held.identity.id.clone())
    }

    fn apply_late(&mut self, mut edit: LateEdit, target: Option<String>) -> Result<(), Error> {
        let identity = &edit.base.identity;
        let target = if edit.earlier.is_some() {
            if target.is_none() {
                return Ok(());
            }
            for patch in &mut edit.patches {
                patch.retain(|key, _| !PLACE.contains(&key.as_str()));
            }
            target
        } else if matches!(edit.base.kind, Kind::Note | Kind::TextBox) {
            self.recovered_editor_entity(&edit.base)
                .map(|held| held.identity.id.clone())
        } else {
            self.get(&identity.id)
                .or_else(|| {
                    let bound = identity.pdf_ref.as_ref()?;
                    self.live()
                        .find(|held| held.identity.pdf_ref.as_ref() == Some(bound))
                })
                .filter(|held| held.kind == edit.base.kind)
                .map(|held| held.identity.id.clone())
        };
        if edit.removes {
            return target.map_or(Ok(()), |id| self.remove(&id));
        }
        let id = match target {
            Some(id) if edit.earlier.is_some() || self.editable_entity(&id).is_ok() => id,
            _ => self.push_copy(edit.base)?,
        };
        for patch in edit.patches {
            self.update(&id, patch)?;
        }
        Ok(())
    }

    /// Creates `source` as a new annotation, under its own id where that is free.
    fn push_copy(&mut self, source: Entity) -> Result<String, Error> {
        if source.kind == Kind::PlacedImage && source.image_data.is_none() {
            return Err(Error::new("history", "An image has no bytes of its own"));
        }
        let mut copy = Entity {
            image_data: source.image_data,
            ..entity(source.kind, source.page_index, source.author, json!({}))
        };
        copy.fields.extend(source.fields);
        // What a read derived describes the annotation it read.
        for derived in ["readOnly", "recoveryData", "frame", "replies"] {
            copy.fields.remove(derived);
        }
        if self.get(&source.identity.id).is_none() {
            copy.identity.id = source.identity.id;
        }
        let id = copy.identity.id.clone();
        self.push(copy)?;
        Ok(id)
    }
}
