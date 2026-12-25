//! Recovered work no open editor can show: the further notes the predecessor had open, and a draft
//! captured over an earlier read than the bytes. Each waits for the read of the bytes and then joins the
//! history as ordinary commands, so Undo takes it back.
//!
//! Since the earlier read a page may have moved, turned or gone, and a page operation gives objects new
//! numbers. A change then goes only onto an annotation that is proven to be the one it was made on, and a
//! place counts only on a page an unchanged annotation proves. The rest stays in the kept copy of the
//! draft, which the reader is told of.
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

/// The pages of the earlier read in this one, as far as annotations prove them.
type Pages = BTreeMap<u32, Option<u32>>;

/// The annotation an edit of an earlier read is proven to be made on.
struct Target {
    id: String,
    page_index: u32,
    same_place: bool,
}

fn proven_pages(late: &[LateEdit], targets: &[Option<Target>]) -> Pages {
    let mut pages = Pages::new();
    for (edit, target) in late.iter().zip(targets) {
        if let Some(target) = target
            && target.same_place
        {
            let page = pages
                .entry(edit.base.page_index)
                .or_insert(Some(target.page_index));
            if *page != Some(target.page_index) {
                *page = None;
            }
        }
    }
    pages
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

    fn names(&self, held: &Entity) -> bool {
        let (mine, own) = (&self.base.identity, &held.identity);
        mine.id == own.id || (mine.pdf_ref.is_some() && mine.pdf_ref == own.pdf_ref)
    }

    /// Whether `held` can be the annotation the edit was made on, whatever its name and page, and if so
    /// whether it stands in the same place of its page.
    fn fits(&self, earlier: &Earlier, held: &Entity) -> Option<bool> {
        if held.kind != self.base.kind {
            return None;
        }
        let mut same_place = true;
        for name in held::fields(held) {
            let now = held::canonical(held, name);
            let same = if earlier.changed.contains(name) {
                earlier.held.get(name) == Some(&held::digest(&now))
            } else {
                held::canonical(&self.base, name) == now
            };
            if same {
                continue;
            }
            if !PLACE.contains(&name) {
                return None;
            }
            same_place = false;
        }
        // On a turned page only the moment of its creation still tells it from another one.
        let created = |entity: &Entity| {
            let at = entity.fields.get("createdAt").and_then(Value::as_u64);
            at.filter(|at| *at > 0)
        };
        (same_place || (created(held).is_some() && created(held) == created(&self.base)))
            .then_some(same_place)
    }
}

impl PilotEdit {
    /// Of the editors whose tab is none of `owners`, one opens in `tab` and the others become edits.
    pub(crate) fn seat_notes(&mut self, notes: &mut NoteDrafts, tab: &str, owners: &[&String]) {
        let (owned, strays): (NoteDrafts, NoteDrafts) = std::mem::take(notes)
            .into_iter()
            .partition(|(id, _)| owners.contains(&id));
        *notes = owned;
        for (_, note) in strays {
            if notes.is_empty() {
                notes.insert(tab.to_owned(), note);
            } else {
                self.late.extend(LateEdit::of_note(note));
            }
        }
    }

    /// Applies what waited for the read of the bytes, in order.
    pub(super) fn apply_late_edits(&mut self) {
        let late = std::mem::take(&mut self.late);
        // All of them first, as an applied edit changes what the next one is compared with.
        let targets: Vec<Option<Target>> = late.iter().map(|edit| self.proven(edit)).collect();
        let pages = proven_pages(&late, &targets);
        let mut failed = false;
        for (edit, target) in late.into_iter().zip(targets) {
            if let Err(error) = self.apply_late(edit, target, &pages) {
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
    fn proven(&self, edit: &LateEdit) -> Option<Target> {
        let earlier = edit.earlier.as_ref()?;
        let mut fitting = self
            .live()
            .filter_map(|held| Some((held, edit.fits(earlier, held)?)));
        let (held, same_place) = fitting.next()?;
        (fitting.next().is_none() && edit.names(held)).then(|| Target {
            id: held.identity.id.clone(),
            page_index: held.page_index,
            same_place,
        })
    }

    fn apply_late(
        &mut self,
        mut edit: LateEdit,
        target: Option<Target>,
        pages: &Pages,
    ) -> Result<(), Error> {
        let identity = &edit.base.identity;
        let target = if edit.earlier.is_some() {
            let page = pages.get(&edit.base.page_index).copied().flatten();
            match (target, page) {
                (Some(target), _) => {
                    if !target.same_place {
                        for patch in &mut edit.patches {
                            patch.retain(|key, _| !PLACE.contains(&key.as_str()));
                        }
                    }
                    Some(target.id)
                }
                // An annotation of this name may be a later state of it.
                (None, Some(page))
                    if identity.pdf_ref.is_none() && self.get(&identity.id).is_none() =>
                {
                    edit.base.page_index = page;
                    None
                }
                // Nothing proves where it belongs: the kept copy has it.
                _ => return Ok(()),
            }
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
