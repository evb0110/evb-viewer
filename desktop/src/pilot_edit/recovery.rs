//! One reader for preflight and replay of Electron's document-drafts v3.
//! It takes the annotation kinds of M17 (text boxes, notes, the four text markups, placed images and
//! shapes): new ones, changes and deletions of saved ones, and open FreeText editors. Entities are held
//! in the predecessor's canonical form, so a draft is the history's own record. A plan that names page,
//! page state or scan cleanup (M21) is refused as a whole, before anything changes. The record's own
//! `metadata` (M18: bookmarks, page labels and the opening page, `IWorkspaceMetadataRecovery`) is taken
//! part by part, each validated, and goes over the next read of the bytes. A changed saved annotation binds by identity to the read of the same working bytes, which the
//! envelope's byte revision pins; the digests of `heldFields` are checked for form only (D28).
use super::{Entity, Error, Kind, NoteDraft, NoteDrafts, PageBox, PilotEdit, geometry::Rect};
use crate::{history::plan::normalize_object_ref, store::manifest::Manifest};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[cfg(test)]
pub(crate) mod tests;

const MAX_SAFE: u64 = (1 << 53) - 1;
const MAX_TEXT: usize = 1_000_000;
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
    #[serde(default)]
    metadata: Option<MetadataRecovery>,
}

/// `workspaceMetadataRecoverySchema`: each part as the predecessor's state holds it, `dirty: true`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MetadataRecovery {
    bookmarks: Option<Part<Vec<Value>>>,
    page_labels: Option<Part<Vec<crate::history::metadata::LabelRange>>>,
    opening_page: Option<Part<Option<u64>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Part<T> {
    revision: u64,
    dirty: bool,
    #[serde(alias = "items", alias = "ranges", alias = "page")]
    value: T,
}

impl MetadataRecovery {
    fn parts(self) -> Option<crate::history::metadata::Recovered> {
        use crate::history::metadata::{Opening, Recovered};
        let valid = |revision: u64, dirty: bool| dirty && revision <= MAX_SAFE;
        let mut parts = Recovered::default();
        if let Some(part) = self.bookmarks {
            if !valid(part.revision, part.dirty) || !part.value.iter().all(bookmark_valid) {
                return None;
            }
            parts.bookmarks = Some(part.value);
        }
        if let Some(part) = self.page_labels {
            let styles = [None, Some("D"), Some("R"), Some("r"), Some("A"), Some("a")];
            if !valid(part.revision, part.dirty)
                || !part.value.iter().all(|range| {
                    range.start_page >= 1
                        && range.start_number >= 1
                        && u64::from(range.start_page) <= MAX_SAFE
                        && range.start_number <= MAX_SAFE
                        && styles.contains(&range.style.as_deref())
                })
            {
                return None;
            }
            parts.labels = Some(part.value);
        }
        if let Some(part) = self.opening_page {
            if !valid(part.revision, part.dirty)
                || part
                    .value
                    .is_some_and(|page| page < 1 || page > u64::from(u32::MAX))
            {
                return None;
            }
            parts.opening = Some(Opening(
                part.value
                    .map(|page| page as u32 - 1)
                    .filter(|index| *index > 0),
            ));
        }
        Some(parts)
    }
}

/// `PDF_BOOKMARK_RECOVERY_ENTRY_SCHEMA`'s shape: a title, a page or none, the style fields and children.
fn bookmark_valid(entry: &Value) -> bool {
    let Value::Object(entry) = entry else {
        return false;
    };
    entry.get("title").is_some_and(Value::is_string)
        && entry.get("pageIndex").is_some_and(|page| {
            page.is_null() || page.as_u64().is_some_and(|p| p <= u64::from(u32::MAX))
        })
        && entry
            .get("namedDest")
            .is_some_and(|name| name.is_null() || name.is_string())
        && entry.get("bold").is_some_and(Value::is_boolean)
        && entry.get("italic").is_some_and(Value::is_boolean)
        && entry
            .get("color")
            .is_some_and(|color| color.is_null() || color.is_string())
        && entry
            .get("items")
            .and_then(Value::as_array)
            .is_some_and(|items| items.iter().all(bookmark_valid))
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
    drafts: Vec<Editor>,
    #[serde(default)]
    metadata: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Editor {
    kind: Kind,
    annotation_id: String,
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
fn portable(mut entity: Entity) -> Entity {
    entity.fields.remove("source");
    entity
}

pub(super) fn encode(
    edits: &PilotEdit,
    notes: &NoteDrafts,
    id: &str,
    revision: u64,
) -> Result<Value, Error> {
    let mut entities = Vec::new();
    let mut drafts = Vec::new();
    let mut changes = Map::new();
    for (entity, fields) in edits.history.annotations().pending_changes() {
        if fields.is_empty() {
            continue;
        }
        changes.insert(entity.identity.id.clone(), json!(fields));
        entities.push(portable(entity.clone()));
    }
    for (tab, note) in notes {
        if note.text.encode_utf16().count() > MAX_TEXT {
            return Err(Error::new("drafts", "The open note is too long to recover"));
        }
        let id = note.base.identity.id.clone();
        // An editor reopened on an annotation the history holds edits its current revision.
        let held = edits.get(&id);
        let entity = portable(held.cloned().unwrap_or_else(|| (*note.base).clone()));
        let mut draft = json!({
            "kind": entity.kind, "annotationId": id,
            "canonicalRevision": entity.revision, "text": note.text,
            "generation": note.generation, "ownerTabId": tab,
        });
        if entity.kind == Kind::TextBox {
            draft["geometry"] = entity.fields["rect"].clone();
        }
        drafts.push(draft);
        if entities
            .iter()
            .any(|known: &Entity| known.identity.id == id)
        {
            continue;
        }
        // A new annotation lists every field; a saved one the editor reopened lists none.
        if held.is_none() {
            changes.insert(id, json!(entity.changed_since(None)));
        }
        entities.push(entity);
    }
    let token = revision.to_string();
    // M18: the metadata parts the bytes lack, as `captureRecovery` keeps them; one-based opening page.
    let unsaved = edits.history.metadata().unsaved();
    let mut metadata = Map::new();
    let generation = edits.generation;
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
    let mut record = json!({"annotationRecovery": {
        "artifactId": "document-drafts", "documentInstanceId": id, "workingCopyRef": null,
        "workingByteRevision": token, "annotationMutationGeneration": edits.generation,
        "payload": {
            "version": 3, "annotationReadRevision": token,
            "annotationMutationGeneration": edits.generation, "changedFields": changes,
            "heldFields": {}, "metadata": {}, "entities": entities, "drafts": drafts
        }
    }});
    if !metadata.is_empty() {
        record["metadata"] = Value::Object(metadata);
    }
    Ok(record)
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
fn validate(entity: &Entity, editor: Option<&Editor>) -> Result<(), &'static str> {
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
    let fresh = entity.identity.pdf_ref.is_none();
    let valid = match entity.kind {
        Kind::TextBox => {
            // Cancel of a new editor discards the proposal; a saved label's
            // text is the baseline a reopened editor returns to.
            text("text").is_some()
                && (editor.is_none() || !fresh || fields["text"] == "")
                && matches!(
                    fields.get("rotation").and_then(Value::as_u64),
                    Some(0 | 90 | 180 | 270)
                )
                && finite(fields.get("fontSize")).is_some_and(|n| n > 0.)
                && hex(fields.get("color"))
                && rect(fields.get("rect")).is_some()
                && editor
                    .and_then(|draft| draft.geometry)
                    .is_none_or(|marker| marker.valid())
        }
        Kind::Note => {
            text("contents").is_some_and(|t| t.encode_utf16().count() <= MAX_TEXT)
                && (editor.is_none() || !fresh || fields["contents"] == "")
                && editor.is_none_or(|draft| draft.geometry.is_none())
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
                            && lines.len() <= 512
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
                && media_resolves(image);
            let stored = image["objectNumber"].as_u64().is_some_and(|n| n > 0)
                && image["generationNumber"].as_u64().is_some();
            rect(fields.get("rect")).is_some()
                && finite(fields.get("rotation")).is_some()
                && image["byteLength"].as_u64().is_some_and(|n| n > 0)
                && digest
                // A new image is written from its own bytes; a saved one moves with its stored image.
                && (raster || (stored && entity.identity.pdf_ref.is_some()))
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
fn media_resolves(image: &Value) -> bool {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let Some(bytes) = image["dataBase64"]
        .as_str()
        .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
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
    let record = Record::deserialize(value).map_err(|_| UNSUPPORTED)?;
    let metadata = match record.metadata {
        Some(metadata) => metadata.parts().ok_or(UNSUPPORTED)?,
        None => Default::default(),
    };
    let envelope = record.annotation_recovery;
    let mut payload = envelope.payload;
    let revision = manifest.current.as_ref().map_or(1, |r| r.id).to_string();
    let instance = &envelope.document_instance_id;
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
        || !payload.metadata.is_empty()
        || (payload.entities.is_empty() && metadata.is_empty())
    {
        return Err(UNSUPPORTED.into());
    }
    let mut recovered = Recovered {
        generation: payload.annotation_mutation_generation,
        metadata,
        ..Default::default()
    };
    let mut editors = BTreeMap::new();
    for draft in payload.drafts {
        if !matches!(draft.kind, Kind::TextBox | Kind::Note)
            || draft.generation > MAX_SAFE
            || draft.text.encode_utf16().count() > MAX_TEXT
            || editors.insert(draft.annotation_id.clone(), draft).is_some()
        {
            return Err(UNSUPPORTED.into());
        }
    }
    for mut entity in payload.entities {
        let id = &entity.identity.id;
        let editor = editors.remove(id);
        // Consuming each entry also rejects duplicate and dangling ids. An entity without one is a
        // saved annotation an open editor names, unchanged.
        let valid_changes = match payload.changed_fields.remove(id) {
            Some(fields) => entity.is_dirty() && changes_valid(&entity, &fields),
            None => {
                editor.is_some()
                    && !entity.is_dirty()
                    && !entity.deleted
                    && entity.identity.pdf_ref.is_some()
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
                if (editor.is_some() && entity.deleted)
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
        page(entity.page_index).ok_or("Cannot locate an annotation in the recovered document")?;
        validate(&entity, editor.as_ref())?;
        if let Some(editor) = editor {
            let owner = editor.owner_tab_id.unwrap_or_else(|| tab.to_owned());
            if entity.kind != editor.kind
                || editor.canonical_revision != entity.revision
                || owner.trim().is_empty()
                || recovered.notes.contains_key(&owner)
            {
                return Err(UNSUPPORTED.into());
            }
            if let Some(marker) = editor.geometry.filter(|_| entity.kind == Kind::TextBox) {
                entity.fields.insert("rect".into(), json!(marker));
            }
            recovered.notes.insert(
                owner,
                NoteDraft {
                    base: entity.into(),
                    text: editor.text,
                    generation: editor.generation,
                },
            );
        } else {
            recovered.entities.push(entity);
        }
    }
    if !payload.changed_fields.is_empty() || !editors.is_empty() {
        return Err(UNSUPPORTED.into());
    }
    Ok(recovered)
}

/// Read-only compatibility for pre-cutover Next sessions. No installed
/// profile can enter this path, and the next edit always writes v3.
pub(super) fn legacy(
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
        metadata: Default::default(),
    })
}
