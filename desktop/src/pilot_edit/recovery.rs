//! One reader for preflight and replay of Electron's document-drafts v3.
//! It takes the annotation kinds of M17 (text boxes, notes, the four text markups, placed images and
//! shapes): new ones, changes and deletions of saved ones, and open FreeText editors. Entities are held
//! in the predecessor's canonical form, so a draft is the history's own record. A plan that names page,
//! page state or scan cleanup (M21) is refused as a whole, before anything changes. The payload's
//! `metadata` (M18: bookmarks, page labels and the opening page, `IWorkspaceMetadataRecovery`) is taken
//! part by part, each validated, and goes over the next read of the bytes. A changed saved annotation binds by identity to the read of the same working bytes, which the
//! envelope's byte revision pins; the digests of `heldFields` are checked for form only (D28).
use super::{Entity, Error, Kind, NoteDraft, NoteDrafts, PageBox, PilotEdit, geometry::Rect};
use crate::{history::plan::normalize_object_ref, store::manifest::Manifest};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
};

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
/// An editor the predecessor has no draft for: a comment on a markup, whose text then also stands in the
/// entity, and an editor of a deleted annotation. One draft that names no active entity of its kind stops
/// the predecessor's draft writer, and an unknown draft kind refuses its whole record.
const DRAFT_EDITOR: &str = "draftEditor";
const UNSUPPORTED: &str = "Unsupported or incomplete annotation recovery data";

/// A single engine read per document on a worker, only for a valid plan
/// that actually needs geometry. Never open paths taken from a draft.
pub(crate) fn pages(path: &Path) -> impl Fn(u32) -> Option<PageBox> + '_ {
    let sizes = std::cell::OnceCell::new();
    move |index| {
        let sizes = sizes.get_or_init(|| crate::engine::read_page_sizes(path).ok());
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
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    annotation_recovery: Envelope,
    /// Where versions up to 25 December 2026 wrote it; the predecessor reads the payload's only.
    #[serde(default)]
    metadata: Option<MetadataRecovery>,
}

/// `workspaceMetadataRecoverySchema`: each part as the predecessor's state holds it, `dirty: true`.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MetadataRecovery {
    bookmarks: Option<BookmarksPart>,
    page_labels: Option<LabelsPart>,
    opening_page: Option<OpeningPart>,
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

impl MetadataRecovery {
    fn parts(self) -> Option<crate::history::metadata::Recovered> {
        use crate::history::metadata::{Opening, Recovered};
        let valid = |revision: u64, dirty: bool| dirty && revision <= MAX_SAFE;
        let mut parts = Recovered::default();
        if let Some(part) = self.bookmarks {
            if !valid(part.revision, part.dirty) {
                return None;
            }
            parts.bookmarks = Some(
                part.items
                    .iter()
                    .map(bookmark)
                    .collect::<Option<Vec<_>>>()?,
            );
        }
        if let Some(part) = self.page_labels {
            let styles = [None, Some("D"), Some("R"), Some("r"), Some("A"), Some("a")];
            if !valid(part.revision, part.dirty)
                || !part.ranges.iter().all(|range| {
                    range.start_page >= 1
                        && range.start_number >= 1
                        && u64::from(range.start_page) <= MAX_SAFE
                        && range.start_number <= MAX_SAFE
                        && styles.contains(&range.style.as_deref())
                })
            {
                return None;
            }
            parts.labels = Some(part.ranges);
        }
        if let Some(part) = self.opening_page {
            if !valid(part.revision, part.dirty)
                || part
                    .page
                    .is_some_and(|page| page < 1 || page > u64::from(u32::MAX))
            {
                return None;
            }
            parts.opening = Some(Opening(
                part.page
                    .map(|page| page as u32 - 1)
                    .filter(|index| *index > 0),
            ));
        }
        Some(parts)
    }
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
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Envelope {
    artifact_id: String,
    document_instance_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    working_copy_ref: Option<PathBuf>,
    working_byte_revision: String,
    annotation_mutation_generation: u64,
    payload: Payload,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Payload {
    version: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    annotation_read_revision: Option<String>,
    annotation_mutation_generation: u64,
    changed_fields: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    held_fields: Map<String, Value>,
    entities: Vec<Entity>,
    drafts: Vec<Draft>,
    #[serde(default)]
    metadata: MetadataRecovery,
}

/// Takes the fields only an open editor proposes back out of an entity's changed ones.
fn withdraw(changed: &mut BTreeMap<String, Vec<String>>, id: &str, names: &[&str]) -> Option<()> {
    if names.is_empty() {
        return Some(());
    }
    let fields = changed.get_mut(id)?;
    fields.retain(|name| !names.contains(&name.as_str()));
    if fields.is_empty() {
        changed.remove(id);
    }
    Some(())
}

impl Payload {
    /// Takes the editors `DRAFT_EDITOR` holds, the style `DRAFT_COMMITTED` stands aside for and the
    /// revision that stood for both back out of their entities.
    fn unfold_editors(&mut self, value: &Value) -> Option<()> {
        for entity in &mut self.entities {
            let id = &entity.identity.id;
            if let Some(revision) = marker(value, id, DRAFT_REVISION) {
                let revision = revision
                    .as_i64()
                    .filter(|revision| (0..=entity.persisted_revision).contains(revision))?;
                entity.revision = revision;
                for draft in self.drafts.iter_mut().filter(|d| d.annotation_id == *id) {
                    draft
                        .fields
                        .insert("canonicalRevision".into(), json!(revision));
                }
            }
            if let Some(committed) = marker(value, id, DRAFT_COMMITTED) {
                let fields = committed.get("fields")?.as_object()?;
                if fields.keys().any(|key| key != "color" && key != "fontSize") {
                    return None;
                }
                let named = committed.get("changes")?.as_array()?;
                let named = named
                    .iter()
                    .map(Value::as_str)
                    .collect::<Option<Vec<_>>>()?;
                withdraw(&mut self.changed_fields, id, &named)?;
                entity.fields.extend(fields.clone());
            }
            let Some(folded) = marker(value, id, DRAFT_EDITOR) else {
                continue;
            };
            let draft = Draft::deserialize(folded.get("draft")?).ok()?;
            if draft.annotation_id != *id {
                return None;
            }
            if let Some(committed) = folded.get("contents") {
                if folded.get("changes") == Some(&Value::Bool(true)) {
                    withdraw(&mut self.changed_fields, id, &["contents"])?;
                }
                entity.fields.insert("contents".into(), committed.clone());
            }
            self.drafts.push(draft);
        }
        Some(())
    }
}

/// What this app keeps under `key` on the recorded identity of `id`.
fn marker<'a>(value: &'a Value, id: &str, key: &str) -> Option<&'a Value> {
    value["annotationRecovery"]["payload"]["entities"]
        .as_array()?
        .iter()
        .find(|saved| saved["identity"]["id"] == id)?["identity"]
        .get(key)
}

// Match identities before decoding the editor. A malformed field in a Next
// editor must not prevent replay of its committed annotation or other edits.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Draft {
    annotation_id: String,
    #[serde(flatten)]
    fields: Map<String, Value>,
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
    /// Bookmarks, labels and the opening page the crash left unsaved (M18).
    pub(super) metadata: crate::history::metadata::Recovered,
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
                "contents" | "position" | "color" | "open" | "recoveryData"
            ),
            Kind::TextMarkup => matches!(
                key,
                "subtype" | "contents" | "quadPoints" | "color" | "opacity" | "selectedText"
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
    entity.materialize_image_data();
    entity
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
    for (tab, note) in notes {
        if note.text.encode_utf16().count() > MAX_TEXT {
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
            // A new editor has nothing earlier to go back to.
            entity.fields.extend(style);
            changes.insert(id, json!(entity.changed_since(None)));
            entities.push(json!(entity));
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
        let mut folded = json!({"draft": draft});
        if !pending_deletion {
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
    let token = revision.to_string();
    // M18: the metadata parts the bytes lack, as `captureRecovery` keeps them; one-based opening page.
    let metadata = metadata_parts(edits.history.metadata().unsaved(), edits.generation);
    if entities.is_empty() && drafts.is_empty() && metadata.is_empty() {
        return Ok(None);
    }
    let payload = json!({
        "version": 3, "annotationReadRevision": token,
        "annotationMutationGeneration": edits.generation, "changedFields": changes,
        "heldFields": {}, "metadata": metadata, "entities": entities, "drafts": drafts
    });
    Ok(Some(envelope(payload, edits.generation, id, &token)))
}

/// The record of recovered metadata a Save cannot write, for the revision it commits.
pub(super) fn encode_waiting(
    parts: crate::history::metadata::Recovered,
    generation: u64,
    id: &str,
    revision: u64,
) -> Value {
    let token = revision.to_string();
    let payload = json!({
        "version": 3, "annotationReadRevision": token,
        "annotationMutationGeneration": generation, "changedFields": {},
        "heldFields": {}, "metadata": metadata_parts(parts, generation), "entities": [], "drafts": []
    });
    envelope(payload, generation, id, &token)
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

fn on_page(value: Option<&Value>) -> bool {
    let inside = |n: f64| (-1e-9..=1.0 + 1e-9).contains(&n);
    let point = |p: &Value| {
        finite(p.get("x")).is_some_and(inside) && finite(p.get("y")).is_some_and(inside)
    };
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
            matches!(
                text("tool"),
                Some("draw" | "rectangle" | "circle" | "line" | "arrow")
            ) && bounds.is_some_and(|r| {
                r.width >= 0.
                    && r.height >= 0.
                    && r.left >= -1e-9
                    && r.top >= -1e-9
                    && r.left + r.width <= 1.0 + 1e-9
                    && r.top + r.height <= 1.0 + 1e-9
            }) && rgb(fields.get("strokeColor")).is_some()
                && finite(fields.get("strokeWidth")).is_some_and(|n| n > 0.)
                && fields
                    .get("fill")
                    .is_some_and(|v| v.is_null() || v == "transparent" || rgb(Some(v)).is_some())
                && finite(fields.get("opacity")).is_some_and(|n| (0.0..=1.0).contains(&n))
                && on_page(fields.get("points"))
                && on_page(fields.get("strokes"))
                && ["pdfSubtype", "lineStartStyle", "lineEndStyle"]
                    .iter()
                    .all(|key| fields.get(*key).is_none_or(Value::is_string))
        }
    };
    if valid { Ok(()) } else { Err(UNSUPPORTED) }
}

/// A draft's image bytes are there and are the image its record names: its length and SHA-256.
fn media_resolves(image: &Value, data_base64: Option<&str>) -> bool {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let Some(bytes) =
        data_base64.and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
    else {
        return false;
    };
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    image["byteLength"].as_u64() == Some(bytes.len() as u64)
        && image["sha256"].as_str() == Some(digest.as_str())
}

/// `heldFields` names, for changed entities, a 28-digit digest per semantic field.
fn held_fields_valid(held: &Map<String, Value>, changed: &BTreeMap<String, Vec<String>>) -> bool {
    held.iter().all(|(id, digests)| {
        changed.contains_key(id)
            && digests.as_object().is_some_and(|digests| {
                digests.values().all(|digest| {
                    digest.as_str().is_some_and(|d| {
                        d.len() == 28 && d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                    })
                })
            })
    })
}

/// The changed fields a draft may name for `entity`: every semantic field of a new one, `deleted` among
/// others for a deleted saved one, and fields of its own kind for a changed saved one.
fn changes_valid(entity: &Entity, names: &[String]) -> bool {
    let semantic = entity.changed_since(None);
    let unique: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    if unique.len() != names.len() || names.iter().any(|name| !semantic.contains(name)) {
        return false;
    }
    if entity.identity.pdf_ref.is_none() {
        return unique == semantic.iter().map(String::as_str).collect();
    }
    if entity.deleted {
        unique.contains("deleted")
    } else {
        !unique.is_empty()
            && !unique
                .iter()
                .any(|name| matches!(*name, "deleted" | "kind" | "pageIndex"))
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
}

/// Electron allocates a session id independently of the directory. Its
/// absolute working ref binds the two. Native omits the transient ref and
/// uses the directory id, which Electron can rebind on claim.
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
    let record = Record::deserialize(value).map_err(|_| UNSUPPORTED)?;
    let envelope = record.annotation_recovery;
    let mut payload = envelope.payload;
    let metadata = record
        .metadata
        .unwrap_or_else(|| std::mem::take(&mut payload.metadata))
        .parts()
        .ok_or(UNSUPPORTED)?;
    let revision = manifest.current.as_ref().map_or(1, |r| r.id).to_string();
    let instance = &envelope.document_instance_id;
    let native = envelope.working_copy_ref.is_none();
    let bound = match envelope.working_copy_ref {
        Some(path) => {
            path.is_absolute() && path == directory.join(format!("document.{}", manifest.ext))
        }
        None => directory.file_name().and_then(|n| n.to_str()) == Some(instance),
    };
    if !bound
        || instance.trim().is_empty()
        || instance.trim() != instance
        || instance.encode_utf16().count() > 512
        || envelope.working_byte_revision != revision
        || payload
            .annotation_read_revision
            .as_ref()
            .is_some_and(|read| read != &revision)
    {
        return Err("Drafts belong to a different document or working revision".into());
    }
    if envelope.artifact_id != "document-drafts"
        || payload.version != 3
        || payload.annotation_mutation_generation != envelope.annotation_mutation_generation
        || payload.annotation_mutation_generation > MAX_SAFE
        || !held_fields_valid(&payload.held_fields, &payload.changed_fields)
    {
        return Err(UNSUPPORTED.into());
    }
    if native {
        payload.unfold_editors(value).ok_or(UNSUPPORTED)?;
    }
    let mut recovered = Recovered {
        generation: payload.annotation_mutation_generation,
        metadata,
        ..Default::default()
    };
    // Versions up to 24 December 2026 wrote a record without edits after a page change; the
    // working bytes hold the work then.
    let recorded_edits = !payload.entities.is_empty();
    let mut editors = BTreeMap::new();
    for draft in payload.drafts {
        if editors.insert(draft.annotation_id, draft.fields).is_some() {
            return Err(UNSUPPORTED.into());
        }
    }
    for mut entity in payload.entities {
        let id = &entity.identity.id;
        let editor = editors.remove(id);
        // Consuming each entry also rejects duplicate and dangling ids. An entity without one is a
        // saved annotation an open editor names, unchanged.
        let changed = payload.changed_fields.remove(id);
        let entity_id = entity.identity.id.clone();
        // The predecessor may carry this app's keys along on an identity; they say nothing there.
        let editing = |key| native.then(|| marker(value, &entity_id, key)).flatten();
        let detachment = editing(DRAFT_DETACHED);
        let marked = detachment == Some(&Value::Bool(true));
        if detachment.is_some()
            && (!marked || editor.is_none() || entity.deleted != changed.is_some())
        {
            return Err(UNSUPPORTED.into());
        }
        // Published native versions paired the deleted PDF-backed entity with
        // its still-open editor, whose revision could predate the tombstone.
        let legacy_deleted = native
            && !marked
            && editor.is_some()
            && entity.deleted
            && entity.identity.pdf_ref.is_some()
            && changed.is_some();
        let detached = marked || legacy_deleted;
        let valid_changes = match &changed {
            Some(fields) => entity.is_dirty() && changes_valid(&entity, fields),
            None => {
                editor.is_some()
                    && (detached
                        || (!entity.is_dirty()
                            && !entity.deleted
                            && entity.identity.pdf_ref.is_some()))
            }
        };
        if id.trim().is_empty()
            || id.encode_utf16().count() > 2_048
            || entity.materialized
            || !(0..=MAX_SAFE as i64).contains(&entity.revision)
            || entity.persisted_revision < -1
            || !valid_changes
        {
            return Err(UNSUPPORTED.into());
        }
        match entity.identity.pdf_ref.as_deref() {
            // A saved annotation, changed or deleted: it binds to the read of these working bytes.
            Some(reference) => {
                if (editor.is_some() && entity.deleted && !detached)
                    || entity.persisted_revision < 0
                    || normalize_object_ref(Some(reference)).as_deref() != Some(reference)
                {
                    return Err(UNSUPPORTED.into());
                }
            }
            None => {
                if entity.persisted_revision != -1 || entity.deleted {
                    return Err(UNSUPPORTED.into());
                }
            }
        }
        let page = page(entity.page_index)
            .ok_or("Cannot locate an annotation in the recovered document")?;
        let mut style = Map::new();
        let mut fallback_style_keys = BTreeSet::new();
        let pending = has_pending_text(&entity);
        if editor.is_some() && !pending && entity.kind == Kind::TextBox {
            // The working bytes supply a reopened label's committed style.
            // An unusable draft colour or size must not cost the user their text.
            // Only fields the reader actually changed join the style patch; older Next
            // drafts without `DRAFT_STYLE` still fall back to the entity's fields,
            // while Electron drafts never place style proposals there.
            let saved = entity.identity.pdf_ref.is_some();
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
                    if let Some(value) = patch.get(key).filter(|&v| saved && usable(Some(v))) {
                        style.insert(key.into(), value.clone());
                    }
                } else if saved && native && valid {
                    style.insert(key.into(), entity.fields[key].clone());
                    fallback_style_keys.insert(key.to_owned());
                }
                if !valid {
                    entity.fields.insert(key.into(), fallback);
                }
            }
        }
        validate(&entity, page)?;
        entity.detach_image_data();
        let changed_set: BTreeSet<String> = changed.into_iter().flatten().collect();
        let Some(fields) = editor else {
            if !changed_set.is_empty() {
                recovered
                    .changed_fields
                    .insert(entity.identity.id.clone(), changed_set);
            }
            recovered.entities.push(entity);
            continue;
        };
        let fresh = entity.identity.pdf_ref.is_none();
        if !native && fresh && pending {
            return Err(UNSUPPORTED.into());
        }
        let editor = Editor::read(fields, &entity, page, legacy_deleted).filter(|editor| {
            let owner = editor.owner_tab_id.as_deref().unwrap_or(tab);
            !owner.trim().is_empty()
                && !recovered.notes.contains_key(owner)
                && (native || editor.style.is_none())
        });
        // Markup already exists when its comment opens. A saved label or note
        // with pending committed edits (such as colour/size changed in Electron
        // while its editor is open) or a reopened Next draft also replays onto
        // the history; fresh Electron drafts with pending text were rejected above.
        if (!detached && (entity.kind == Kind::TextMarkup || pending))
            || (detached && entity.deleted && !changed_set.is_empty())
        {
            if !changed_set.is_empty() {
                recovered
                    .changed_fields
                    .insert(entity.identity.id.clone(), changed_set.clone());
            }
            recovered.entities.push(entity.clone());
        }
        let Some(editor) = editor else {
            if native && !detached && matches!(entity.kind, Kind::TextBox | Kind::Note) {
                continue;
            }
            return Err(UNSUPPORTED.into());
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
        recovered.notes.insert(
            editor.owner_tab_id.unwrap_or_else(|| tab.to_owned()),
            NoteDraft {
                base: entity.into(),
                existing,
                style,
                text: editor.text,
                generation: editor.generation,
                grows,
                recovered: true,
                recovered_style_keys: fallback_style_keys,
                recovered_changed_fields: changed_set,
            },
        );
    }
    if !payload.changed_fields.is_empty()
        || !editors.is_empty()
        || (recorded_edits
            && recovered.entities.is_empty()
            && recovered.notes.is_empty()
            && recovered.metadata.is_empty())
    {
        return Err(UNSUPPORTED.into());
    }
    Ok(recovered)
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
        changed_fields: Default::default(),
        notes,
        metadata: Default::default(),
    })
}
