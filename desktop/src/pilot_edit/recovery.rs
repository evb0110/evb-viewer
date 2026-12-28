//! One reader for preflight and replay of Electron's document-drafts v3.
//! It takes the annotation kinds of M17 (text boxes, notes, the four text markups, placed images and
//! shapes): new ones, changes and deletions of saved ones, and open editors. Entities are held
//! in the predecessor's canonical form, so a draft is the history's own record. The payload's
//! `metadata` (M18: bookmarks, page labels and the opening page, `IWorkspaceMetadataRecovery`) is taken
//! part by part and goes over the next read of the bytes. A changed saved annotation binds by identity to
//! the read of the same working bytes, which the envelope's byte revision pins.
//!
//! The envelope is refused as a whole: another document, working revision or version, or a list that is
//! not one. Inside it every entry stands alone: one this app cannot read costs no other, and `unread`
//! then has the stored draft kept beside the document. `heldFields` prove an annotation of an earlier
//! read (`held`); this app writes none, as its drafts always follow the read (D28).
use super::{
    Entity, Error, Kind, NoteDraft, NoteDrafts, PageBox, PilotEdit,
    geometry::Rect,
    late_edits::{Earlier, LateEdit},
};
use crate::{history::plan::normalize_object_ref, store::manifest::Manifest};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
};

pub(super) mod held;
#[cfg(test)]
pub(crate) mod tests;

const MAX_SAFE: u64 = (1 << 53) - 1;
const MAX_TEXT: usize = 1_000_000;
/// On a changed saved label's identity: the colour and size its open editor proposes.
const DRAFT_STYLE: &str = "draftStyle";
/// On the same identity: what `DRAFT_STYLE` replaced. The predecessor commits a colour or a size at once
/// and reads them on the entity, among its changed fields, so the proposal stands there for it.
const DRAFT_COMMITTED: &str = "draftCommitted";
/// On an identity whose changes only its open editor proposes: the revision the entity has without them.
/// The predecessor takes a changed entity only at a revision above its saved one, so the record shows one.
const DRAFT_REVISION: &str = "draftRevision";
/// A native editor whose original annotation has been removed.
const DRAFT_DETACHED: &str = "draftDetached";
/// On a text box's identity: where its open editor was placed, while the text still sizes the box.
const DRAFT_GROWS: &str = "draftGrows";
/// An editor the predecessor has no draft for: a comment on a markup and an editor of a deleted annotation.
/// Its text then also stands in the entity, the only part that outlives the predecessor. A deleted one is
/// there with that text, not deleted, as a Save writes it; `deletion` names the changes it really has. One draft that names no active entity of its kind stops
/// the predecessor's draft writer, and an unknown draft kind refuses its whole record.
const DRAFT_EDITOR: &str = "draftEditor";
const UNSUPPORTED: &str = "Unsupported or incomplete annotation recovery data";

/// A single engine read per document on a worker, only for a valid plan
/// that actually needs geometry. Never open paths taken from a draft.
pub(crate) fn pages(path: &Path) -> impl Fn(u32) -> Option<PageBox> + use<> {
    let path = path.to_owned();
    let sizes = std::cell::OnceCell::new();
    move |index| {
        let sizes = sizes.get_or_init(|| crate::engine::read_page_sizes(&path).ok());
        let page = sizes.as_ref()?.pages.get(index as usize)?;
        Some(PageBox {
            view_box: [
                page.x_points,
                page.y_points,
                page.x_points + page.width_points,
                page.y_points + page.height_points,
            ],
            rotation: crate::layout::quarter(page.rotation),
            user_unit: page.user_unit,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    annotation_recovery: Envelope,
    /// Where versions up to 25 December 2026 wrote it; the predecessor reads the payload's only.
    #[serde(default)]
    metadata: Value,
}

/// Whether `value` has a key other than the `known` ones.
fn extra(value: &Value, known: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.keys().any(|key| !known.contains(&key.as_str())))
}

// Each part under its own key only: `items`, `ranges`, `page`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BookmarksPart {
    revision: u64,
    dirty: bool,
    items: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LabelsPart {
    revision: u64,
    dirty: bool,
    ranges: Vec<crate::history::metadata::LabelRange>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpeningPart {
    revision: u64,
    dirty: bool,
    /// Required; `null` is the default page.
    #[serde(deserialize_with = "Option::deserialize")]
    page: Option<u64>,
}

/// `workspaceMetadataRecoverySchema`: each part as the predecessor's state holds it, `dirty: true`.
/// A part out of its schema sets `unread` and leaves the others.
fn metadata(value: &Value, unread: &mut bool) -> crate::history::metadata::Recovered {
    let mut parts = crate::history::metadata::Recovered::default();
    let Some(map) = value.as_object() else {
        *unread |= !value.is_null();
        return parts;
    };
    for (key, part) in map.iter().filter(|(_, part)| !part.is_null()) {
        let read = match key.as_str() {
            "bookmarks" => bookmarks(part).map(|read| parts.bookmarks = Some(read)),
            "pageLabels" => labels(part).map(|read| parts.labels = Some(read)),
            "openingPage" => opening(part).map(|read| parts.opening = Some(read)),
            _ => None,
        };
        *unread |= read.is_none();
    }
    parts
}

fn bookmarks(part: &Value) -> Option<Vec<Value>> {
    let part = BookmarksPart::deserialize(part).ok()?;
    if !part.dirty || part.revision > MAX_SAFE {
        return None;
    }
    part.items.iter().map(bookmark).collect()
}

fn labels(part: &Value) -> Option<Vec<crate::history::metadata::LabelRange>> {
    let part = LabelsPart::deserialize(part).ok()?;
    let styles = [None, Some("D"), Some("R"), Some("r"), Some("A"), Some("a")];
    (part.dirty
        && part.revision <= MAX_SAFE
        && part.ranges.iter().all(|range| {
            range.start_page >= 1
                && range.start_number >= 1
                && u64::from(range.start_page) <= MAX_SAFE
                && range.start_number <= MAX_SAFE
                && styles.contains(&range.style.as_deref())
        }))
    .then_some(part.ranges)
}

fn opening(part: &Value) -> Option<crate::history::metadata::Opening> {
    let part = OpeningPart::deserialize(part).ok()?;
    if !part.dirty
        || part.revision > MAX_SAFE
        || part
            .page
            .is_some_and(|page| page < 1 || page > u64::from(u32::MAX))
    {
        return None;
    }
    Some(crate::history::metadata::Opening(
        part.page
            .map(|page| page as u32 - 1)
            .filter(|index| *index > 0),
    ))
}

/// `PDF_BOOKMARK_RECOVERY_ENTRY_SCHEMA` (`pdfBookmarkEntry.ts`): the entry rebuilt from its known keys,
/// as the predecessor's object schema keeps them, or `None` when any of them is malformed.
fn bookmark(entry: &Value) -> Option<Value> {
    let entry = entry.as_object()?;
    let field = |key: &str| entry.get(key);
    let nullable_string = |key: &str| matches!(field(key), Some(Value::Null | Value::String(_)));
    let page_ok = match field("pageIndex")? {
        Value::Null => true,
        page => safe_integer(page).is_some_and(|page| (0..i64::from(u32::MAX)).contains(&page)),
    };
    let ratio_ok = match field("pageYRatio") {
        None | Some(Value::Null) => true,
        Some(ratio) => ratio.as_f64().is_some_and(|r| (0.0..=1.0).contains(&r)),
    };
    if !field("title")?.is_string()
        || !page_ok
        || !ratio_ok
        || !nullable_string("namedDest")
        || !field("bold")?.is_boolean()
        || !field("italic")?.is_boolean()
        || !nullable_string("color")
        || field("originalDestination").is_some_and(|d| !destination_valid(d))
        || field("originalAction").is_some_and(|a| !action_valid(a))
        || field("originalNamedDest").is_some_and(|n| !name_valid(n))
    {
        return None;
    }
    let items = field("items")?
        .as_array()?
        .iter()
        .map(bookmark)
        .collect::<Option<Vec<_>>>()?;
    let mut out = Map::new();
    for key in [
        "title",
        "pageIndex",
        "pageYRatio",
        "originalDestination",
        "originalAction",
        "originalNamedDest",
        "namedDest",
        "bold",
        "italic",
        "color",
    ] {
        if let Some(value) = field(key) {
            out.insert(key.into(), value.clone());
        }
    }
    out.insert("items".into(), Value::Array(items));
    Some(Value::Object(out))
}

/// A JSON number within JavaScript's safe integers (`v.safeInteger()`).
fn safe_integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= MAX_SAFE as f64).then_some(number as i64)
}

/// A finite number that is also finite as a 32-bit float (`Math.fround`).
fn finite_f32(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|v| v.is_finite() && (v as f32).is_finite())
}

/// `PDF_BOOKMARK_ORIGINAL_DESTINATION_SCHEMA`.
fn destination_valid(value: &Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    let count = match map.get("kind").and_then(Value::as_str) {
        Some("XYZ") => 3,
        Some("Fit" | "FitB") => 0,
        Some("FitH" | "FitV" | "FitBH" | "FitBV") => 1,
        Some("FitR") => 4,
        _ => return false,
    };
    let target_ok = match map.get("sourceTarget") {
        Some(Value::Object(reference)) => {
            reference.len() == 2
                && reference
                    .get("num")
                    .and_then(safe_integer)
                    .is_some_and(|n| (1..=i64::from(u32::MAX)).contains(&n))
                && reference
                    .get("gen")
                    .and_then(safe_integer)
                    .is_some_and(|g| (0..=65_535).contains(&g))
        }
        Some(page) => safe_integer(page).is_some_and(|p| (0..=i64::from(u32::MAX)).contains(&p)),
        None => false,
    };
    let coordinates_ok = map
        .get("coordinates")
        .and_then(Value::as_array)
        .is_some_and(|c| c.len() == count && c.iter().all(|v| v.is_null() || finite_f32(v)));
    map.len() == 3 && target_ok && coordinates_ok
}

/// `bookmarkActionBytesSchema`: at most 16,383 bytes.
fn bytes_valid(value: &Value) -> bool {
    value.as_array().is_some_and(|bytes| {
        bytes.len() <= 16_383
            && bytes
                .iter()
                .all(|b| safe_integer(b).is_some_and(|b| (0..=255).contains(&b)))
    })
}

/// `BOOKMARK_NAME_SCHEMA`: one of `name`, `literal` or `hex`, and nothing else.
fn name_valid(value: &Value) -> bool {
    let Some(map) = value.as_object().filter(|map| map.len() == 1) else {
        return false;
    };
    match map.iter().next() {
        Some((key, Value::String(name))) if key == "name" => name.len() <= 16_383,
        Some((key, bytes)) if key == "literal" || key == "hex" => bytes_valid(bytes),
        _ => false,
    }
}

/// `PDF_BOOKMARK_ACTION_SCHEMA`: within its size and nesting ceilings, then a dictionary of values.
fn action_valid(value: &Value) -> bool {
    // `isWithinBookmarkActionCeilings`: every value and string unit counts; arrays nest a level.
    let mut size = 0usize;
    let mut pending = vec![(value, 0usize)];
    while let Some((current, depth)) = pending.pop() {
        size += 1 + current.as_str().map_or(0, |s| s.encode_utf16().count());
        if size > 65_536 || depth > 64 {
            return false;
        }
        match current {
            Value::Array(items) => pending.extend(items.iter().map(|item| (item, depth + 1))),
            Value::Object(map) => pending.extend(map.values().map(|item| (item, depth))),
            _ => {}
        }
    }
    dict_valid(value)
}

fn dict_valid(value: &Value) -> bool {
    let Some(map) = value.as_object().filter(|map| map.len() == 1) else {
        return false;
    };
    map.get("dict")
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            entries.iter().all(|entry| {
                matches!(entry.as_array().map(Vec::as_slice),
                Some([Value::String(_), value]) if action_value_valid(value))
            })
        })
}

fn action_value_valid(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) => true,
        Value::Number(_) => safe_integer(value).is_some(),
        Value::Array(items) => items.iter().all(action_value_valid),
        Value::Object(map) => match map.keys().next().map(String::as_str) {
            Some("real") if map.len() == 1 => finite_f32(&map["real"]),
            Some("dict") => dict_valid(value),
            _ => name_valid(value),
        },
        Value::String(_) => false,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    artifact_id: String,
    document_instance_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    working_copy_ref: Option<PathBuf>,
    working_byte_revision: String,
    annotation_mutation_generation: u64,
    payload: Payload,
}

/// The lists only. Each entry is decoded on its own.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Payload {
    version: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    annotation_read_revision: Option<String>,
    annotation_mutation_generation: u64,
    changed_fields: Map<String, Value>,
    #[serde(default)]
    held_fields: Value,
    entities: Vec<Value>,
    drafts: Vec<Value>,
    #[serde(default)]
    metadata: Value,
}

/// What a draft holds of one annotation.
#[derive(Clone)]
struct Entry {
    entity: Entity,
    changed: Option<BTreeSet<String>>,
    /// The open editor, without the id it was found by.
    editor: Option<Map<String, Value>>,
}

impl Entry {
    /// Takes the fields only an open editor proposes back out of the changed ones.
    fn withdraw(&mut self, names: &[&str]) -> Option<()> {
        if names.is_empty() {
            return Some(());
        }
        let changed = self.changed.as_mut()?;
        changed.retain(|name| !names.contains(&name.as_str()));
        if changed.is_empty() {
            self.changed = None;
        }
        Some(())
    }

    /// Takes the editor `DRAFT_EDITOR` holds, the style `DRAFT_COMMITTED` stands aside for and the
    /// revision that stood for both back out of the entity.
    fn unfold(mut self, identity: &Value) -> Option<Self> {
        if let Some(revision) = identity.get(DRAFT_REVISION) {
            let revision = revision
                .as_i64()
                .filter(|revision| (0..=self.entity.persisted_revision).contains(revision))?;
            self.entity.revision = revision;
            if let Some(editor) = &mut self.editor {
                editor.insert("canonicalRevision".into(), json!(revision));
            }
        }
        if let Some(committed) = identity.get(DRAFT_COMMITTED) {
            let fields = committed.get("fields")?.as_object()?;
            if fields.keys().any(|key| key != "color" && key != "fontSize") {
                return None;
            }
            let named = committed.get("changes")?.as_array()?;
            let named = named
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()?;
            self.withdraw(&named)?;
            self.entity.fields.extend(fields.clone());
        }
        if let Some(folded) = identity.get(DRAFT_EDITOR) {
            let mut editor = folded.get("draft")?.as_object()?.clone();
            let id = editor.remove("annotationId")?;
            if id.as_str() != Some(&self.entity.identity.id) || self.editor.is_some() {
                return None;
            }
            if let Some(text) = folded.get("text") {
                let deletion = folded.get("deletion")?.as_array()?.iter();
                let names = deletion.map(|name| name.as_str().map(str::to_owned));
                self.changed = Some(names.collect::<Option<_>>()?);
                self.entity.deleted = true;
                let key = text_key(self.entity.kind)?;
                self.entity.fields.insert(key.into(), text.clone());
            } else if let Some(committed) = folded.get("contents") {
                if folded.get("changes") == Some(&Value::Bool(true)) {
                    self.withdraw(&["contents"])?;
                }
                self.entity
                    .fields
                    .insert("contents".into(), committed.clone());
            }
            self.editor = Some(editor);
        }
        Some(self)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Editor {
    kind: Kind,
    style: Option<Value>,
    canonical_revision: i64,
    text: String,
    geometry: Option<Rect>,
    generation: u64,
    // Electron drafts without this extension belong to the claiming tab.
    owner_tab_id: Option<String>,
}

#[derive(Default)]
pub(crate) struct Recovered {
    pub(super) generation: u64,
    pub(super) entities: Vec<Entity>,
    pub(super) changed_fields: HashMap<String, BTreeSet<String>>,
    pub(super) notes: NoteDrafts,
    pub(super) review: crate::ocr::review::Drafts,
    /// Bookmarks, labels and the opening page the crash left unsaved (M18).
    pub(super) metadata: crate::history::metadata::Recovered,
    /// Work no open editor can show: applied after the read of the bytes, in this order.
    pub(super) late: Vec<LateEdit>,
    /// The draft holds something these fields do not.
    pub(super) unread: bool,
}

/// Fields a kind's entity may carry beside its semantic ones: timestamps, and what a read derives.
fn known(kind: Kind, key: &str) -> bool {
    matches!(key, "createdAt" | "modifiedAt" | "replies")
        || match kind {
            Kind::TextBox => matches!(
                key,
                "text"
                    | "rect"
                    | "rotation"
                    | "fontSize"
                    | "color"
                    | "frame"
                    | "readOnly"
                    | "recoveryData"
            ),
            Kind::Note => matches!(
                key,
                "contents" | "position" | "color" | "open" | "readOnly" | "recoveryData"
            ),
            Kind::TextMarkup => matches!(
                key,
                "subtype"
                    | "contents"
                    | "quadPoints"
                    | "color"
                    | "opacity"
                    | "selectedText"
                    | "recoveryData"
            ),
            Kind::PlacedImage => matches!(key, "rect" | "rotation" | "image"),
            Kind::Shape => matches!(
                key,
                "tool"
                    | "pdfSubtype"
                    | "lineStartStyle"
                    | "lineEndStyle"
                    | "rect"
                    | "points"
                    | "strokes"
                    | "strokeColor"
                    | "strokeWidth"
                    | "fill"
                    | "opacity"
            ),
        }
}

/// The record a draft holds of an entity: its canonical fields, without what only this app derives.
/// A restored picture with its own copy becomes a new picture: the predecessor saves only the
/// reference of one that has both, which fails when the file has lost the image.
fn portable(entity: Entity) -> Entity {
    let mut entity = super::own_picture(&entity).unwrap_or(entity);
    entity.fields.remove("source");
    entity.fields.remove("generatedName");
    entity.materialize_image_data();
    entity
}

pub(super) fn recoverable(
    notes: &NoteDrafts,
    prior: impl FnOnce() -> std::io::Result<Option<(String, Value)>>,
) -> Result<(std::borrow::Cow<'_, NoteDrafts>, Option<Error>), Error> {
    if !notes.values().any(is_too_long) {
        return Ok((std::borrow::Cow::Borrowed(notes), None));
    }
    let old = prior().map_err(|e| super::store_error(crate::store::StoreError::Io(e)))?;
    let mut kept = notes.clone();
    kept.0.retain_mut(|(_, n)| {
        if !is_too_long(n) {
            return true;
        }
        let Some(text) = old
            .as_ref()
            .and_then(|(_, record)| stored_text(record, n.id()))
        else {
            return false;
        };
        n.text = text.to_owned();
        true
    });
    Ok((
        std::borrow::Cow::Owned(kept),
        Some(
            Error::new("drafts", "The open note is too long to recover")
                .with_reason(crate::engine::UserReason::RecoveryNoteTooLong),
        ),
    ))
}

pub(super) fn is_too_long(note: &NoteDraft) -> bool {
    note.text.encode_utf16().count() > MAX_TEXT
}

/// Whether the `record` holds the text of an open editor of one of the annotations `ids`.
pub(super) fn holds_note(record: &Value, ids: &[String]) -> bool {
    ids.iter().any(|id| stored_text(record, id).is_some())
}

fn stored_text<'a>(record: &'a Value, id: &str) -> Option<&'a str> {
    let payload = &record["annotationRecovery"]["payload"];
    let list = |key: &str| payload[key].as_array().into_iter().flatten();
    let folded = list("entities").map(|e| &e["identity"][DRAFT_EDITOR]["draft"]);
    list("drafts")
        .chain(folded)
        .find(|draft| draft["annotationId"] == id)?["text"]
        .as_str()
}

/// The record a crash leaves of the edits the working bytes lack.
/// `None` when they hold every edit, as after a page change that wrote them: the
/// document is unsaved, but there is nothing to replay.
pub(super) fn encode(
    edits: &PilotEdit,
    notes: &NoteDrafts,
    id: &str,
    revision: u64,
) -> Result<Option<Value>, Error> {
    let mut entities = Vec::new();
    let mut drafts = Vec::new();
    let mut changes = Map::new();
    for (entity, fields) in edits.history.annotations().pending_changes() {
        if fields.is_empty() {
            continue;
        }
        changes.insert(entity.identity.id.clone(), json!(fields));
        entities.push(json!(portable(entity.clone())));
    }
    let committed: BTreeSet<String> = changes.keys().cloned().collect();
    for (index, (tab, note)) in notes.iter().enumerate() {
        if is_too_long(note) {
            return Err(Error::new("drafts", "The open note is too long to recover")
                .with_reason(crate::engine::UserReason::RecoveryNoteTooLong));
        }
        let id = note.base.identity.id.clone();
        // An editor reopened on an annotation the history holds edits its current revision.
        let held = edits.get(&id);
        let detached = note.existing && held.is_none();
        let pending_deletion = detached && changes.contains_key(&id);
        let canonical = if pending_deletion {
            edits.history.annotations().get(&id)
        } else {
            held
        };
        let mut entity = portable(canonical.cloned().unwrap_or_else(|| (*note.base).clone()));
        if detached && !pending_deletion {
            entity.deleted = false;
        }
        let mut draft = json!({
            "kind": entity.kind, "annotationId": id,
            "canonicalRevision": entity.revision, "text": note.text,
            "generation": note.generation, "ownerTabId": tab,
        });
        if entity.kind == Kind::TextBox {
            draft["geometry"] = note
                .style
                .get("rect")
                .unwrap_or(if detached {
                    &note.base.fields["rect"]
                } else {
                    &entity.fields["rect"]
                })
                .clone();
        }
        // Geometry has its own v3 field. Keep the original box on the
        // annotation so cancelling a recovered drag restores its position.
        let mut style = note.style.clone();
        style.remove("rect");
        if detached {
            if !pending_deletion {
                entities.push(json!(entity));
            }
            let recorded = entities
                .iter_mut()
                .find(|e| e["identity"]["id"] == id)
                .expect("the detached editor has an entity");
            recorded["identity"][DRAFT_DETACHED] = json!(true);
            recorded["identity"][DRAFT_STYLE] = json!(style);
        } else if held.is_none() {
            // A new editor has nothing earlier to go back to, but its style still counts as chosen by hand.
            entity.fields.extend(style.clone());
            changes.insert(id, json!(entity.changed_since(None)));
            let mut recorded = json!(entity);
            if !style.is_empty() {
                recorded["identity"][DRAFT_STYLE] = json!(style);
            }
            entities.push(recorded);
        } else {
            let written = !changes.contains_key(&id);
            if written {
                entities.push(json!(entity));
            }
            let recorded = entities
                .iter_mut()
                .find(|e| e["identity"]["id"] == id)
                .expect("the reopened editor has an entity");
            // An empty patch still says that the reader proposed nothing: recovery then does not
            // replay unchanged fields like a rounded fontSize.
            if entity.identity.pdf_ref.is_some() && (written || !style.is_empty()) {
                recorded["identity"][DRAFT_STYLE] = json!(style);
            }
            if !style.is_empty() {
                let fields = changes
                    .entry(id)
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .expect("changed fields are a list");
                let mut named = Vec::new();
                let mut committed = Map::new();
                for (key, value) in &style {
                    let earlier = std::mem::replace(&mut recorded[key.as_str()], value.clone());
                    committed.insert(key.clone(), earlier);
                    if !fields.iter().any(|name| name == key.as_str()) {
                        fields.push(json!(key));
                        named.push(key.clone());
                    }
                }
                recorded["identity"][DRAFT_COMMITTED] =
                    json!({"fields": committed, "changes": named});
                // Earlier builds read the patch of a new label in its editor, and refuse any
                // editor key beyond the old ones on a PDF-backed label.
                if entity.identity.pdf_ref.is_none() {
                    draft["style"] = json!(style);
                }
            }
        }
        if let Some(placed) = note.grows
            && let Some(entity) = entities
                .iter_mut()
                .find(|entity| entity["identity"]["id"] == note.id())
        {
            entity["identity"][DRAFT_GROWS] = json!(placed);
        }
        if entity.kind != Kind::TextMarkup && !pending_deletion {
            drafts.push(draft);
            continue;
        }
        let recorded = entities
            .iter_mut()
            .find(|entity| entity["identity"]["id"] == note.id())
            .expect("the editor has an entity");
        // Put this editor before the next ordinary draft. The original index
        // breaks ties when several adjacent editors live inside entities.
        let mut folded = json!({"draft": draft, "before": drafts.len(), "index": index});
        if pending_deletion {
            let key = text_key(entity.kind).expect("the editor has a text");
            if !note.text.trim().is_empty() && recorded[key] != note.text.as_str() {
                folded["text"] = std::mem::replace(&mut recorded[key], json!(note.text));
                recorded["deleted"] = json!(false);
                let names = changes[note.id()]
                    .as_array_mut()
                    .expect("changed fields are a list");
                folded["deletion"] = json!(names);
                names.retain(|name| name != "deleted" && name != key);
                names.push(json!(key));
            }
        } else {
            folded["contents"] = recorded["contents"].take();
            recorded["contents"] = json!(note.text);
            if !detached && folded["contents"] != recorded["contents"] {
                let fields = changes
                    .entry(note.id())
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .expect("changed fields are a list");
                if !fields.iter().any(|name| name == "contents") {
                    fields.push(json!("contents"));
                    folded["changes"] = json!(true);
                }
            }
        }
        recorded["identity"][DRAFT_EDITOR] = folded;
    }
    for entity in &mut entities {
        let id = entity["identity"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let (Some(revision), Some(persisted)) = (
            entity["revision"].as_i64(),
            entity["persistedRevision"].as_i64(),
        ) else {
            continue;
        };
        if !changes.contains_key(&id) || revision > persisted {
            continue;
        }
        entity["revision"] = json!(persisted + 1);
        if !committed.contains(&id) {
            entity["identity"][DRAFT_REVISION] = json!(revision);
        }
        for draft in drafts.iter_mut().filter(|d| d["annotationId"] == id) {
            draft["canonicalRevision"] = json!(persisted + 1);
        }
    }
    // M18: the metadata parts the bytes lack, as `captureRecovery` keeps them; one-based opening page.
    // A part nobody changed is absent, a removed one is there and empty.
    let metadata = metadata_parts(edits.history.metadata().unsaved(), edits.generation);
    let work = if entities.is_empty() && drafts.is_empty() && metadata.is_empty() {
        None
    } else {
        Some(
            json!({"changedFields": changes, "metadata": metadata, "entities": entities, "drafts": drafts}),
        )
    };
    Ok(record_with_review(
        work,
        &edits.review,
        edits.generation,
        id,
        revision,
    ))
}

pub(super) fn record_with_review(
    work: Option<Value>,
    review: &crate::ocr::review::Drafts,
    generation: u64,
    id: &str,
    revision: u64,
) -> Option<Value> {
    let review = review.records();
    if work.is_none() && review.is_empty() {
        return None;
    }
    let token = revision.to_string();
    let mut payload = work.unwrap_or_else(
        || json!({"changedFields": {}, "metadata": {}, "entities": [], "drafts": []}),
    );
    payload["version"] = json!(3);
    payload["annotationReadRevision"] = json!(token);
    payload["annotationMutationGeneration"] = json!(generation);
    payload["heldFields"] = json!({});
    if !review.is_empty() {
        payload["textReview"] = json!(review);
    }
    Some(envelope(payload, generation, id, &token))
}

fn envelope(payload: Value, generation: u64, id: &str, token: &str) -> Value {
    json!({"annotationRecovery": {
        "artifactId": "document-drafts", "documentInstanceId": id, "workingCopyRef": null,
        "workingByteRevision": token, "annotationMutationGeneration": generation,
        "payload": payload
    }})
}

fn metadata_parts(
    unsaved: crate::history::metadata::Recovered,
    generation: u64,
) -> Map<String, Value> {
    let mut metadata = Map::new();
    if let Some(items) = unsaved.bookmarks {
        metadata.insert(
            "bookmarks".into(),
            json!({"revision": generation, "dirty": true, "items": items}),
        );
    }
    if let Some(ranges) = unsaved.labels {
        metadata.insert(
            "pageLabels".into(),
            json!({"revision": generation, "dirty": true, "ranges": ranges}),
        );
    }
    if let Some(crate::history::metadata::Opening(index)) = unsaved.opening {
        metadata.insert(
            "openingPage".into(),
            json!({"revision": generation, "dirty": true, "page": index.map(|index| index + 1)}),
        );
    }
    metadata
}

pub(super) fn rgb(value: Option<&Value>) -> Option<[u8; 3]> {
    super::kinds::rgb(value)
}

fn hex(value: Option<&Value>) -> bool {
    value.is_some_and(|v| v.is_null() || rgb(Some(v)).is_some())
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn font_size(value: Option<&Value>) -> bool {
    finite(value).is_some_and(|n| n > 0.)
}

fn rect(value: Option<&Value>) -> Option<Rect> {
    serde_json::from_value(value?.clone())
        .ok()
        .filter(Rect::valid)
}

/// The limits of the shape writer (`validate_shape_geometry`): the rounding it takes at the page edge,
/// how many page sizes a line or drawing may reach, and the widest stroke in points.
const PAGE_EDGE_SLACK: f64 = 1e-6;
const SHAPE_REACH: f64 = 10_000.;
const MAX_SHAPE_STROKE_WIDTH: f64 = 1_000_000.;

fn on_page(n: f64) -> bool {
    (-PAGE_EDGE_SLACK..=1. + PAGE_EDGE_SLACK).contains(&n)
}

fn in_reach(n: f64) -> bool {
    n.abs() <= SHAPE_REACH
}

fn points_fit(value: Option<&Value>, fits: fn(f64) -> bool) -> bool {
    let point =
        |p: &Value| finite(p.get("x")).is_some_and(fits) && finite(p.get("y")).is_some_and(fits);
    value.is_none_or(|v| {
        v.as_array().is_some_and(|items| {
            items.iter().all(|item| match item {
                Value::Array(stroke) => !stroke.is_empty() && stroke.iter().all(point),
                other => point(other),
            })
        })
    })
}

/// Checks one entity's own fields before replay reads them (`hasKindFields`, within the page).
fn validate(entity: &Entity, page: PageBox) -> Result<(), &'static str> {
    let fields = &entity.fields;
    if fields.keys().any(|key| !known(entity.kind, key))
        || ["createdAt", "modifiedAt"].iter().any(|&key| {
            fields
                .get(key)
                .is_some_and(|v| !v.is_null() && v.as_u64().is_none_or(|v| v > MAX_SAFE))
        })
        || fields.get("replies").is_some_and(|v| !v.is_array())
        || !fields.contains_key("createdAt")
    {
        return Err(UNSUPPORTED);
    }
    let text = |key| fields.get(key).and_then(Value::as_str);
    let valid = match entity.kind {
        Kind::TextBox => {
            let Some(rotation @ (0 | 90 | 180 | 270)) =
                fields.get("rotation").and_then(Value::as_u64)
            else {
                return Err(UNSUPPORTED);
            };
            let fits = |marker: Rect| marker.valid_label(page, rotation as u16);
            text("text").is_some()
                && font_size(fields.get("fontSize"))
                && hex(fields.get("color"))
                && super::kinds::bounds(entity).is_some_and(fits)
        }
        Kind::Note => {
            text("contents").is_some_and(|t| t.encode_utf16().count() <= MAX_TEXT)
                && rect(fields.get("position")).is_some()
                && hex(fields.get("color"))
                && fields.get("open").is_some_and(Value::is_boolean)
        }
        Kind::TextMarkup => {
            matches!(
                text("subtype"),
                Some("Highlight" | "Underline" | "StrikeOut" | "Squiggly")
            ) && text("contents").is_some()
                && hex(fields.get("color"))
                && fields.get("opacity").is_some_and(|v| {
                    v.is_null() || finite(Some(v)).is_some_and(|n| (0.0..=1.0).contains(&n))
                })
                && fields
                    .get("quadPoints")
                    .and_then(Value::as_array)
                    .is_some_and(|lines| {
                        !lines.is_empty()
                            && lines.len() <= super::kinds::limits::MARKUP_GEOMETRY_ITEMS
                            && lines.iter().all(|line| rect(Some(line)).is_some())
                    })
        }
        Kind::PlacedImage => {
            let image = fields.get("image").unwrap_or(&Value::Null);
            let digest = image["sha256"]
                .as_str()
                .is_some_and(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()));
            let raster = image["kind"] == "raster"
                && matches!(image["mimeType"].as_str(), Some("image/png" | "image/jpeg"))
                && image["width"]
                    .as_u64()
                    .is_some_and(|n| (1..=32_768).contains(&n))
                && image["height"]
                    .as_u64()
                    .is_some_and(|n| (1..=32_768).contains(&n))
                && media_resolves(image, entity.image_data_base64());
            let stored = image["objectNumber"].as_u64().is_some_and(|n| n > 0)
                && image["generationNumber"].as_u64().is_some();
            rect(fields.get("rect")).is_some()
                && finite(fields.get("rotation")).is_some()
                && image["byteLength"].as_u64().is_some_and(|n| n > 0)
                && digest
                // A new image is written from its own bytes; a saved one moves with its stored image, and
                // returns with it after a saved deletion.
                && (raster || stored)
        }
        Kind::Shape => {
            let bounds: Option<Rect> = fields
                .get("rect")
                .and_then(|r| serde_json::from_value(r.clone()).ok());
            // A line or drawing of another program can reach past the page.
            let fits = match text("tool") {
                Some("rectangle" | "circle") => on_page,
                _ => in_reach,
            };
            matches!(
                text("tool"),
                Some("draw" | "rectangle" | "circle" | "line" | "arrow")
            ) && bounds.is_some_and(|r| {
                r.width >= 0.
                    && r.height >= 0.
                    && [r.left, r.top, r.left + r.width, r.top + r.height]
                        .into_iter()
                        .all(fits)
            }) && (text("strokeColor") == Some("transparent")
                || rgb(fields.get("strokeColor")).is_some())
                && finite(fields.get("strokeWidth"))
                    .is_some_and(|n| (0. ..=MAX_SHAPE_STROKE_WIDTH).contains(&n))
                && fields
                    .get("fill")
                    .is_some_and(|v| v.is_null() || v == "transparent" || rgb(Some(v)).is_some())
                && finite(fields.get("opacity")).is_some_and(|n| (0.0..=1.0).contains(&n))
                && points_fit(fields.get("points"), fits)
                && points_fit(fields.get("strokes"), fits)
                && ["pdfSubtype", "lineStartStyle", "lineEndStyle"]
                    .iter()
                    .all(|key| fields.get(*key).is_none_or(Value::is_string))
        }
    };
    if valid { Ok(()) } else { Err(UNSUPPORTED) }
}

/// Whether `data_base64` decodes under standard base64 to `byte_length` bytes with lowercase
/// hex SHA-256 `sha256`.
pub(crate) fn raster_bytes_match(data_base64: &str, byte_length: u64, sha256: &str) -> bool {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    base64::engine::general_purpose::STANDARD
        .decode(data_base64)
        .ok()
        .is_some_and(|bytes| {
            bytes.len() as u64 == byte_length
                && crate::store::witness::hex(&Sha256::digest(&bytes)) == sha256
        })
}

/// A draft's image bytes are there and are the image its record names: its length and SHA-256.
fn media_resolves(image: &Value, data_base64: Option<&str>) -> bool {
    let (Some(data), Some(length), Some(expected)) = (
        data_base64,
        image["byteLength"].as_u64(),
        image["sha256"].as_str(),
    ) else {
        return false;
    };
    raster_bytes_match(data, length, expected)
}

/// The field that holds what the reader types into an annotation of `kind`.
fn text_key(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::TextBox => Some("text"),
        Kind::Note | Kind::TextMarkup => Some("contents"),
        _ => None,
    }
}

/// A new field is just a proposal. Reopening a nonempty label or sticky
/// before its first Save gives the same id both a history entry and a field.
fn has_pending_text(entity: &Entity) -> bool {
    let key = match entity.kind {
        Kind::TextBox => "text",
        Kind::Note => "contents",
        _ => return false,
    };
    entity.is_dirty()
        && (entity.identity.pdf_ref.is_some()
            || entity
                .fields
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty()))
}

impl Editor {
    fn read(
        fields: Map<String, Value>,
        entity: &Entity,
        page: PageBox,
        legacy_deleted: bool,
    ) -> Option<Self> {
        let draft = Self::deserialize(Value::Object(fields)).ok()?;
        let geometry_ok = match draft.kind {
            Kind::TextBox => {
                let rotation = entity.fields.get("rotation")?.as_u64()? as u16;
                draft
                    .geometry
                    .is_none_or(|rect| rect.valid_label(page, rotation))
            }
            Kind::Note | Kind::TextMarkup => draft.geometry.is_none(),
            _ => false,
        };
        // The predecessor writes the open comment of a markup as a note's.
        let same_kind = draft.kind == entity.kind
            || (draft.kind == Kind::Note && entity.kind == Kind::TextMarkup);
        (same_kind
            && (draft.canonical_revision == entity.revision
                || (legacy_deleted && (0..=entity.revision).contains(&draft.canonical_revision)))
            && draft.generation <= MAX_SAFE
            && draft.text.encode_utf16().count() <= MAX_TEXT
            && geometry_ok)
            .then_some(draft)
    }

    /// The text of an editor `read` refuses: its place, size and colour are the annotation's then.
    fn text_of(fields: &Map<String, Value>, entity: &Entity) -> Option<Self> {
        let text = fields.get("text")?.as_str()?;
        (matches!(entity.kind, Kind::TextBox | Kind::Note | Kind::TextMarkup)
            && text.encode_utf16().count() <= MAX_TEXT)
            .then(|| Self {
                kind: entity.kind,
                style: None,
                canonical_revision: entity.revision,
                text: text.to_owned(),
                geometry: None,
                generation: 0,
                owner_tab_id: fields
                    .get("ownerTabId")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
    }
}

/// Decodes the entries of one draft, each on its own.
struct Reader<'a> {
    /// Written by this app, whose keys stand on the identities.
    native: bool,
    page: &'a dyn Fn(u32) -> Option<PageBox>,
    recovered: Recovered,
    /// The open editors, each with the tab it names.
    open: Vec<(Option<String>, NoteDraft)>,
}

impl Reader<'_> {
    /// Notes that something of an entry stays behind.
    fn unread(&mut self) {
        self.recovered.unread = true;
    }

    /// The names a draft may give as changed: every semantic field of a new annotation, `deleted` among
    /// others for a deleted saved one, and fields of its own kind for a changed saved one.
    fn changes(&mut self, entity: &Entity, named: BTreeSet<String>) -> BTreeSet<String> {
        let semantic: BTreeSet<String> = entity.changed_since(None).into_iter().collect();
        if named == semantic && entity.identity.pdf_ref.is_none() {
            return semantic;
        }
        let whole = named == semantic;
        let mut names: BTreeSet<String> = named.intersection(&semantic).cloned().collect();
        let understood = if entity.identity.pdf_ref.is_none() {
            names = semantic;
            false
        } else if entity.deleted {
            !names.insert("deleted".into()) && names.len() == named.len()
        } else {
            names.retain(|name| !matches!(name.as_str(), "deleted" | "kind" | "pageIndex"));
            whole || names.len() == named.len()
        };
        if !understood {
            self.unread();
        }
        names
    }

    /// Takes one entity with its changed fields and its open editor; `None` when nothing of it can be read.
    fn entry(
        &mut self,
        raw: &Value,
        changed: Option<BTreeSet<String>>,
        editor: Option<Map<String, Value>>,
    ) -> Option<()> {
        // The predecessor may carry this app's keys along on an identity; they say nothing there.
        let identity = self.native.then(|| raw.get("identity")).flatten();
        let editing = |key: &str| identity.and_then(|identity| identity.get(key));
        let mut entry = Entry {
            entity: Entity::deserialize(raw).ok()?,
            changed,
            editor,
        };
        if let Some(identity) = identity
            && [DRAFT_REVISION, DRAFT_COMMITTED, DRAFT_EDITOR]
                .iter()
                .any(|key| identity.get(key).is_some())
        {
            // Unfolded wrongly, the entity still stands as the predecessor would read it.
            match entry.clone().unfold(identity) {
                Some(unfolded) => entry = unfolded,
                None => self.unread(),
            }
        }
        let Entry {
            mut entity,
            mut changed,
            mut editor,
        } = entry;
        let id = entity.identity.id.clone();
        if id.trim().is_empty()
            || id.encode_utf16().count() > 2_048
            || !(0..=MAX_SAFE as i64).contains(&entity.revision)
            || entity.persisted_revision < -1
        {
            return None;
        }
        let (kind, fields) = (entity.kind, entity.fields.len());
        entity.fields.retain(|key, _| known(kind, key));
        if entity.fields.len() != fields {
            self.unread();
        }
        let detachment = editing(DRAFT_DETACHED);
        let marked = detachment == Some(&Value::Bool(true));
        if detachment.is_some()
            && (!marked || editor.is_none() || entity.deleted != changed.is_some())
        {
            return None;
        }
        // Published native versions paired the deleted PDF-backed entity with
        // its still-open editor, whose revision could predate the tombstone.
        let legacy_deleted = self.native
            && !marked
            && editor.is_some()
            && entity.deleted
            && entity.identity.pdf_ref.is_some()
            && changed.is_some();
        let detached = marked || legacy_deleted;
        if entity.deleted && !detached && editor.take().is_some() {
            self.unread();
        }
        match entity.identity.pdf_ref.as_deref() {
            // A saved annotation, changed or deleted: it binds to the read of these working bytes. The
            // predecessor sets its saved revision to -1 when a Save raced with the change.
            Some(reference) => {
                if normalize_object_ref(Some(reference)).as_deref() != Some(reference) {
                    return None;
                }
            }
            // Nothing names the object a deletion removes.
            None if entity.deleted => return None,
            // The bytes may hold an earlier state of it that the predecessor had not found again.
            None => {
                if entity.persisted_revision >= 0 || entity.materialized {
                    entity.persisted_revision = -1;
                    self.unread();
                }
            }
        }
        entity.materialized = false;
        let fresh = entity.identity.pdf_ref.is_none();
        if changed.is_none() && fresh && !detached {
            self.unread();
            changed = Some(entity.changed_since(None).into_iter().collect());
        }
        changed = changed
            .map(|named| self.changes(&entity, named))
            .filter(|names| !names.is_empty());
        if changed.is_none() && editor.is_none() {
            return None;
        }
        if changed.is_some() && !entity.is_dirty() {
            // A value set back to what the file had: the revision is the saved one, the field still differs.
            entity.persisted_revision = entity.revision - 1;
        } else if changed.is_none() && !detached && entity.is_dirty() {
            // A saved annotation an open editor names, as the bytes hold it.
            entity.persisted_revision = entity.revision;
        }
        let page = (self.page)(entity.page_index)?;
        let mut style = Map::new();
        let mut fallback_style_keys = BTreeSet::new();
        let pending = has_pending_text(&entity);
        if editor.is_some() && !pending && entity.kind == Kind::TextBox {
            // The working bytes supply a reopened label's committed style.
            // An unusable draft colour or size must not cost the user their text.
            // Only fields the reader actually changed join the style patch; older Next
            // drafts without `DRAFT_STYLE` still fall back to the entity's fields,
            // while Electron drafts never place style proposals there.
            let explicit = editing(DRAFT_STYLE).and_then(Value::as_object);
            for (key, usable, fallback) in [
                ("color", hex as fn(Option<&Value>) -> bool, Value::Null),
                (
                    "fontSize",
                    font_size as fn(Option<&Value>) -> bool,
                    json!(14.),
                ),
            ] {
                let valid = usable(entity.fields.get(key));
                if let Some(patch) = explicit {
                    if let Some(value) = patch.get(key).filter(|&v| usable(Some(v))) {
                        style.insert(key.into(), value.clone());
                    }
                } else if !fresh && self.native && valid {
                    style.insert(key.into(), entity.fields[key].clone());
                    fallback_style_keys.insert(key.to_owned());
                }
                if !valid {
                    entity.fields.insert(key.into(), fallback);
                }
            }
        }
        validate(&entity, page).ok()?;
        entity.detach_image_data();
        let changed = changed.unwrap_or_default();
        // A new field is a proposal until it is committed: its entity comes with the editor only.
        let committed = if detached {
            entity.deleted && !changed.is_empty()
        } else {
            editor.is_none()
                || pending
                || entity.kind == Kind::TextMarkup
                || (!changed.is_empty() && !matches!(entity.kind, Kind::TextBox | Kind::Note))
        };
        if committed {
            if !changed.is_empty() {
                self.recovered.changed_fields.insert(id, changed.clone());
            }
            self.recovered.entities.push(entity.clone());
        }
        let Some(fields) = editor else {
            return Some(());
        };
        let read = Editor::read(fields.clone(), &entity, page, legacy_deleted)
            .filter(|editor| self.native || editor.style.is_none());
        let editor = match read {
            Some(editor) => editor,
            None => {
                self.unread();
                match Editor::text_of(&fields, &entity) {
                    Some(editor) => editor,
                    None => return Some(()),
                }
            }
        };
        if let Some(marker) = editor.geometry {
            if fresh && !pending && !detached {
                // A new, uncommitted field has no earlier box to restore.
                entity.fields.insert("rect".into(), json!(marker));
            } else if super::kinds::bounds(&entity) != Some(marker) {
                style.insert("rect".into(), json!(marker));
            }
        }
        let grows = editing(DRAFT_GROWS)
            .filter(|_| entity.kind == Kind::TextBox)
            .and_then(|placed| Rect::deserialize(placed).ok())
            .filter(|placed| {
                let rotation = entity.fields["rotation"].as_u64().unwrap_or(0) as u16;
                placed.valid_label(page, rotation)
            });
        if entity.kind == Kind::TextBox
            && (pending || detached)
            && let Some(patch) = editor.style.as_ref().or_else(|| editing(DRAFT_STYLE))
        {
            if rgb(patch.get("color")).is_some() {
                style.insert("color".into(), patch["color"].clone());
            }
            if font_size(patch.get("fontSize")) {
                style.insert("fontSize".into(), patch["fontSize"].clone());
            }
        }
        let existing = detached || !fresh || pending || entity.kind == Kind::TextMarkup;
        if detached {
            entity.deleted = true;
        }
        self.open.push((
            editor.owner_tab_id.filter(|tab| !tab.trim().is_empty()),
            NoteDraft {
                base: entity.into(),
                existing,
                style,
                text: editor.text,
                generation: editor.generation,
                grows,
                recovered: true,
                recovered_style_keys: fallback_style_keys,
                recovered_changed_fields: changed,
            },
        ));
        Some(())
    }

    /// Only a second inline label needs to wait for import.
    fn into_recovered(self, tab: &str) -> Recovered {
        let mut recovered = self.recovered;
        let mut open = self.open;
        open.sort_by_key(|(owner, note)| {
            (owner.is_none(), note.annotation().kind != Kind::TextBox)
        });
        for (owner, note) in open {
            let owner = owner.unwrap_or_else(|| tab.to_owned());
            if let Some(label) = recovered.notes.seat(owner, note) {
                recovered.late.extend(LateEdit::of_note(label));
            }
        }
        recovered
    }

    /// The draft was captured over an earlier read than the working bytes. Each change waits for the read
    /// and goes only where `heldFields` prove that it belongs; the kept copy has the others.
    fn into_earlier(self, held: &Value) -> Recovered {
        let mut recovered = self.recovered;
        recovered.unread = true;
        let earlier = |id: &str, changed: BTreeSet<String>| Earlier {
            changed,
            held: BTreeMap::deserialize(&held[id]).unwrap_or_default(),
        };
        let mut notes: Vec<NoteDraft> = self.open.into_iter().map(|(_, note)| note).collect();
        for entity in std::mem::take(&mut recovered.entities) {
            let id = &entity.identity.id;
            let changed = recovered.changed_fields.remove(id).unwrap_or_default();
            let earlier = earlier(id, changed);
            let note = notes
                .iter()
                .position(|note| !entity.deleted && note.id() == id)
                .map(|index| notes.remove(index));
            recovered
                .late
                .push(LateEdit::of_earlier(entity, earlier, note));
        }
        recovered.late.extend(notes.into_iter().filter_map(|note| {
            let earlier = earlier(note.id(), note.recovered_changed_fields.clone());
            Some(LateEdit::of_note(note)?.made_on(earlier))
        }));
        recovered
    }
}

/// Electron allocates a session id independently of the directory. Its
/// absolute working ref binds the two. Native omits the transient ref and
/// uses the directory id, which Electron can rebind on claim.
fn checked_record(
    value: &Value,
    directory: &Path,
    electron_ext: Option<&str>,
    revision: &str,
) -> Result<Record, String> {
    let record = Record::deserialize(value).map_err(|_| UNSUPPORTED)?;
    let envelope = &record.annotation_recovery;
    let payload = &envelope.payload;
    let instance = &envelope.document_instance_id;
    let bound = match &envelope.working_copy_ref {
        Some(path) => electron_ext.is_some_and(|ext| {
            path.is_absolute() && path.as_path() == directory.join(format!("document.{ext}"))
        }),
        None => directory.file_name().and_then(|n| n.to_str()) == Some(instance),
    };
    if !bound
        || instance.trim().is_empty()
        || instance.trim() != instance
        || instance.encode_utf16().count() > 512
        || envelope.working_byte_revision != revision
    {
        return Err("Drafts belong to a different document or working revision".into());
    }
    if envelope.artifact_id != "document-drafts"
        || payload.version != 3
        || payload.annotation_mutation_generation != envelope.annotation_mutation_generation
        || payload.annotation_mutation_generation > MAX_SAFE
    {
        return Err(UNSUPPORTED.into());
    }
    Ok(record)
}

/// The record of a Save can hold drafts for a revision that never committed. Its envelope must
/// still belong to this directory and to the revision under which it was written.
pub(crate) fn check_save_state(
    value: &Value,
    directory: &Path,
    revision: &str,
) -> Result<(), String> {
    // Only native v3 drafts have ever been written in a combined record.
    if value["annotationRecovery"]["payload"]["native"] == 1 {
        return Err(UNSUPPORTED.into());
    }
    checked_record(value, directory, None, revision).map(drop)
}

pub(crate) fn decode(
    value: &Value,
    directory: &Path,
    manifest: &Manifest,
    tab: &str,
    page: impl Fn(u32) -> Option<PageBox>,
) -> Result<Recovered, String> {
    // The record says who wrote it. Early Next versions wrote this one, and Next's documents can
    // move into another profile.
    if value["annotationRecovery"]["payload"]["native"] == 1 {
        return legacy(value, tab, page);
    }
    let revision = manifest.current.as_ref().map_or(1, |r| r.id).to_string();
    let record = checked_record(value, directory, Some(&manifest.ext), &revision)?;
    let native = record.annotation_recovery.working_copy_ref.is_none();
    let payload = record.annotation_recovery.payload;
    // A document whose pages cannot be read now can have them at the next start.
    if !payload.entities.is_empty() && page(0).is_none() {
        return Err("Cannot locate an annotation in the recovered document".into());
    }
    let recorded = &value["annotationRecovery"];
    let mut unread = extra(value, &["annotationRecovery", "metadata"])
        || extra(
            recorded,
            &[
                "artifactId",
                "documentInstanceId",
                "workingCopyRef",
                "workingByteRevision",
                "annotationMutationGeneration",
                "payload",
            ],
        )
        || extra(
            &recorded["payload"],
            &[
                "version",
                "annotationReadRevision",
                "annotationMutationGeneration",
                "changedFields",
                "heldFields",
                "entities",
                "drafts",
                "textReview",
                "metadata",
            ],
        );
    let mut review = crate::ocr::review::Drafts::default();
    if let Some(saved) = recorded["payload"].get("textReview") {
        if let Some(entries) = saved.as_array() {
            for entry in entries {
                if review.restore_page(entry).is_none() {
                    unread = true;
                }
            }
        } else {
            unread = true;
        }
    }
    let beside = Some(&record.metadata).filter(|metadata| !metadata.is_null());
    let metadata = metadata(beside.unwrap_or(&payload.metadata), &mut unread);
    // Match identities before decoding an editor, so that one with a malformed
    // field does not cost its committed annotation.
    let mut editors = BTreeMap::new();
    let mut order = BTreeMap::new();
    for (index, draft) in payload.drafts.into_iter().enumerate() {
        let Value::Object(mut fields) = draft else {
            unread = true;
            continue;
        };
        match fields.remove("annotationId") {
            Some(Value::String(id)) if !editors.contains_key(&id) => {
                order.insert(id.clone(), (index as u64, u64::MAX));
                editors.insert(id, fields);
            }
            _ => unread = true,
        }
    }
    let mut changed_fields = payload.changed_fields;
    let mut reader = Reader {
        native,
        page: &page,
        recovered: Recovered {
            generation: payload.annotation_mutation_generation,
            review,
            metadata,
            unread,
            ..Default::default()
        },
        open: Vec::new(),
    };
    let mut seen = BTreeSet::new();
    for raw in &payload.entities {
        let id = raw["identity"]["id"].as_str().unwrap_or_default();
        let folded = &raw["identity"][DRAFT_EDITOR];
        if native
            && let (Some(before), Some(index)) =
                (folded["before"].as_u64(), folded["index"].as_u64())
        {
            order.insert(id.to_owned(), (before, index));
        }
        // An entity without changed fields is a saved annotation an open editor names, unchanged.
        let changed = changed_fields.remove(id).and_then(|names| {
            let names = BTreeSet::<String>::deserialize(names).ok();
            if names.is_none() {
                reader.unread();
            }
            names
        });
        let read = seen
            .insert(id)
            .then(|| reader.entry(raw, changed, editors.remove(id)))
            .flatten();
        if read.is_none() {
            reader.unread();
        }
    }
    if !changed_fields.is_empty() || !editors.is_empty() {
        reader.unread();
    }
    // Versions up to 24 December 2026 wrote a record without edits after a page change; the
    // working bytes hold the work then.
    if (!payload.entities.is_empty() || reader.recovered.unread)
        && reader.recovered.entities.is_empty()
        && reader.open.is_empty()
        && reader.recovered.metadata.is_empty()
        && reader.recovered.review.pending().is_none()
    {
        return Err(UNSUPPORTED.into());
    }
    let earlier = payload
        .annotation_read_revision
        .is_some_and(|read| read != revision)
        && !payload.entities.is_empty();
    Ok(if earlier {
        reader.into_earlier(&payload.held_fields)
    } else {
        // The last restored card takes focus. Pending history entries come first in
        // entities, regardless of where their editors were in the recorded drafts.
        let mut recovered = reader.into_recovered(tab);
        recovered
            .notes
            .0
            .sort_by_key(|(_, note)| order.get(note.id()).copied());
        recovered
    })
}

/// Read-only compatibility for sessions of early Next versions. The next edit
/// always writes v3.
fn legacy(
    value: &Value,
    tab: &str,
    page: impl Fn(u32) -> Option<PageBox>,
) -> Result<Recovered, String> {
    #[derive(Deserialize)]
    struct OldNote {
        page: u32,
        rect: [f64; 4],
        text: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct OldPayload {
        entities: Vec<Entity>,
        #[serde(default)]
        note_drafts: BTreeMap<String, OldNote>,
        note_draft: Option<OldNote>,
    }
    let envelope = &value["annotationRecovery"];
    if envelope["workingByteRevision"] != "native" {
        return Err(UNSUPPORTED.into());
    }
    let mut old = OldPayload::deserialize(&envelope["payload"]).map_err(|_| UNSUPPORTED)?;
    if let Some(note) = old.note_draft {
        old.note_drafts.insert(tab.to_owned(), note);
    }
    let mut notes = NoteDrafts::new();
    for (owner, note) in old.note_drafts {
        let index = note.page.checked_sub(1).ok_or(UNSUPPORTED)?;
        let mut draft = NoteDraft::new(index, page(index).ok_or(UNSUPPORTED)?, note.rect, 14.)
            .map_err(|e| e.to_string())?;
        draft.text = note.text;
        notes.insert(owner, draft);
    }
    for entity in &mut old.entities {
        let bounds = page(entity.page_index).ok_or(UNSUPPORTED)?;
        let fields = &mut entity.fields;
        match entity.kind {
            Kind::TextBox => {
                let rect = serde_json::from_value(fields.get("rect").ok_or(UNSUPPORTED)?.clone())
                    .map_err(|_| UNSUPPORTED)?;
                let marker = Rect::from_pdf(bounds, rect).map_err(|e| e.to_string())?;
                fields.insert("rect".into(), json!(marker));
                fields.insert("color".into(), json!("#111827"));
                fields.insert("rotation".into(), json!(0));
            }
            Kind::TextMarkup => {
                let lines = fields.remove("lines").ok_or(UNSUPPORTED)?;
                fields.remove("quads");
                fields.remove("bounds");
                fields.insert("quadPoints".into(), lines);
                fields.insert("contents".into(), json!(""));
                fields.insert("color".into(), json!("#ffdf40"));
                fields.insert("opacity".into(), json!(0.5));
            }
            _ => return Err(UNSUPPORTED.into()),
        }
    }
    Ok(Recovered {
        generation: envelope["annotationMutationGeneration"]
            .as_u64()
            .unwrap_or_default(),
        entities: old.entities,
        notes,
        ..Default::default()
    })
}
