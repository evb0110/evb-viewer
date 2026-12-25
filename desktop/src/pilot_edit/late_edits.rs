//! Recovered work no open editor can show: the further notes the predecessor had open, and a draft
//! captured before the pages moved. Each waits for the read of the bytes and then joins the history as
//! ordinary commands, so Undo takes it back. One whose annotation is gone goes in as a new one.
use super::{Entity, Error, Kind, NoteDraft, NoteDrafts, PilotEdit, entity};
use crate::history::semantic::Snapshot;
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, sync::Arc};

/// Where an annotation stands on its page. It is the read's own once the pages have moved.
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
    /// The pages may have moved: the fields in which the annotation may differ from the read.
    moved: Option<BTreeSet<String>>,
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
            moved: None,
        })
    }

    /// The `changed` fields of an entity captured before the pages moved, then its open editor.
    pub(super) fn of_moved(
        entity: Entity,
        changed: BTreeSet<String>,
        note: Option<NoteDraft>,
    ) -> Self {
        // The raster of an image stays with its annotation, outside the fields.
        let fields = entity
            .fields
            .iter()
            .filter(|(key, _)| changed.contains(*key) && *key != "image")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let editor = note.and_then(Self::of_note);
        let mut edit = Self {
            removes: entity.deleted,
            base: entity,
            patches: std::iter::once(fields)
                .chain(editor.into_iter().flat_map(|editor| editor.patches))
                .collect(),
            moved: None,
        }
        .moved();
        edit.moved = Some(changed);
        edit
    }

    /// Leaves the place of the annotation to the read.
    pub(super) fn moved(mut self) -> Self {
        for patch in &mut self.patches {
            patch.retain(|key, _| !PLACE.contains(&key.as_str()));
        }
        self.moved = Some(BTreeSet::new());
        self
    }

    /// Whether `held` is the annotation the edit was made on.
    fn is_of(&self, held: &Entity) -> bool {
        let Some(changed) = &self.moved else {
            return held.kind == self.base.kind;
        };
        held.kind == self.base.kind
            && Snapshot::from_entity(held)
                .changed_fields(&self.base)
                .iter()
                .all(|name| {
                    changed.contains(name) || name == "pageIndex" || PLACE.contains(&name.as_str())
                })
    }
}

impl PilotEdit {
    /// Of the editors whose tab is none of `owners`, one opens in `tab` and the others become edits.
    pub(crate) fn seat_notes(&mut self, notes: &mut NoteDrafts, tab: &str, owners: &[&String]) {
        let strays: Vec<String> = notes
            .keys()
            .filter(|id| !owners.contains(id))
            .cloned()
            .collect();
        for id in strays {
            let note = notes.remove(&id).expect("listed above");
            if notes.is_empty() {
                notes.insert(tab.to_owned(), note);
            } else {
                self.late.extend(LateEdit::of_note(note));
            }
        }
    }

    /// Applies what waited for the read of the bytes, in order.
    pub(super) fn apply_late_edits(&mut self) {
        for edit in std::mem::take(&mut self.late) {
            if let Err(error) = self.apply_late(edit) {
                stderr_line!("evb-viewer-next: an unsaved change could not be replayed: {error}");
            }
        }
    }

    fn apply_late(&mut self, edit: LateEdit) -> Result<(), Error> {
        let identity = &edit.base.identity;
        let target = self
            .get(&identity.id)
            .or_else(|| {
                let bound = identity.pdf_ref.as_ref()?;
                self.live()
                    .find(|held| held.identity.pdf_ref.as_ref() == Some(bound))
            })
            .filter(|held| edit.is_of(held))
            .map(|held| held.identity.id.clone());
        if edit.removes {
            return target.map_or(Ok(()), |id| self.remove(&id));
        }
        let id = match target.filter(|id| self.editable_entity(id).is_ok()) {
            Some(id) => id,
            None => self.push_copy(edit.base)?,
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
