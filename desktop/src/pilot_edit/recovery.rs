//! One reader for preflight and replay of Electron's document-drafts v3.
//! The pilot writes new FreeText and Highlight entities, undone creations
//! that have already reached the PDF, and open FreeText editors. Refuse a
//! wider plan as a whole until its authoring path can also save it.
use super::{Entity, Error, Kind, NoteDraft, NoteDrafts, PageBox, PilotEdit, geometry::Rect};
use crate::{history::plan::normalize_object_ref, store::manifest::Manifest};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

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
}

fn changed(entity: &Entity) -> Result<&'static [&'static str], &'static str> {
    if entity.deleted {
        return Ok(&["deleted"]);
    }
    match entity.kind {
        Kind::TextBox => Ok(&[
            "kind",
            "pageIndex",
            "deleted",
            "author",
            "text",
            "rect",
            "rotation",
            "fontSize",
            "color",
        ]),
        Kind::TextMarkup => Ok(&[
            "kind",
            "pageIndex",
            "deleted",
            "author",
            "subtype",
            "contents",
            "quadPoints",
            "color",
            "opacity",
        ]),
        _ => Err(UNSUPPORTED),
    }
}

/// Store fractions of the rotated crop, never the engine's PDF coordinates.
fn canonical(mut entity: Entity) -> Result<Entity, Error> {
    let fields = &mut entity.fields;
    let missing = || Error::new("drafts", UNSUPPORTED);
    match entity.kind {
        Kind::TextBox => {
            let rect = fields.remove("markerRect").ok_or_else(missing)?;
            fields.insert("rect".into(), rect);
        }
        Kind::TextMarkup => {
            fields.remove("quads");
            fields.remove("bounds");
            let lines = fields.remove("lines").ok_or_else(missing)?;
            fields.insert("quadPoints".into(), lines);
        }
        _ => return Err(missing()),
    }
    Ok(entity)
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
    let pending = edits.history.annotations().list().filter(|entity| {
        entity.is_dirty() && (!entity.deleted || entity.identity.pdf_ref.is_some())
    });
    for entity in pending {
        entities.push(canonical(entity.clone())?);
    }
    for (tab, note) in notes {
        if note.text.encode_utf16().count() > MAX_TEXT {
            return Err(Error::new("drafts", "The open note is too long to recover"));
        }
        let entity = canonical((*note.base).clone())?;
        drafts.push(json!({
            "kind": "text-box", "annotationId": entity.identity.id,
            "canonicalRevision": entity.revision, "text": note.text,
            "geometry": entity.fields["rect"], "generation": note.generation,
            "ownerTabId": tab,
        }));
        entities.push(entity);
    }
    for entity in &entities {
        let fields = changed(entity).map_err(|reason| Error::new("drafts", reason))?;
        if changes
            .insert(entity.identity.id.clone(), json!(fields))
            .is_some()
        {
            return Err(Error::new("drafts", "Duplicate annotation identity"));
        }
    }
    let token = revision.to_string();
    Ok(json!({"annotationRecovery": {
        "artifactId": "document-drafts", "documentInstanceId": id, "workingCopyRef": null,
        "workingByteRevision": token, "annotationMutationGeneration": edits.generation,
        "payload": {
            "version": 3, "annotationReadRevision": token,
            "annotationMutationGeneration": edits.generation, "changedFields": changes,
            "heldFields": {}, "metadata": {}, "entities": entities, "drafts": drafts
        }
    }}))
}

pub(super) fn rgb(value: Option<&Value>) -> Option<[u8; 3]> {
    let s = value?.as_str()?.strip_prefix('#')?;
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(s, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

fn project(entity: &mut Entity, page: PageBox, editor: Option<&Editor>) -> Result<(), String> {
    let fields = &mut entity.fields;
    if !fields.contains_key("color")
        || (!fields["color"].is_null() && rgb(fields.get("color")).is_none())
        || ["createdAt", "modifiedAt"].iter().any(|&key| {
            fields
                .get(key)
                .is_some_and(|v| !v.is_null() && v.as_u64().is_none_or(|v| v > MAX_SAFE))
        })
        || fields.keys().any(|k| {
            !matches!(
                k.as_str(),
                "createdAt"
                    | "modifiedAt"
                    | "text"
                    | "fontSize"
                    | "color"
                    | "rotation"
                    | "rect"
                    | "subtype"
                    | "contents"
                    | "quadPoints"
                    | "opacity"
                    | "selectedText"
            )
        })
    {
        return Err(UNSUPPORTED.into());
    }
    match entity.kind {
        Kind::TextBox => {
            // Cancel of a new editor discards the proposal. Reopening an
            // existing label for editing needs a baseline to return to.
            if !fields.get("text").is_some_and(Value::is_string)
                || (editor.is_some() && fields["text"] != "")
                || !matches!(
                    fields.get("rotation").and_then(Value::as_u64),
                    Some(0 | 90 | 180 | 270)
                )
                || !fields
                    .get("fontSize")
                    .and_then(Value::as_f64)
                    .is_some_and(|n| n > 0.)
            {
                return Err(UNSUPPORTED.into());
            }
            let original: Rect = serde_json::from_value(fields.remove("rect").ok_or(UNSUPPORTED)?)
                .map_err(|_| UNSUPPORTED)?;
            if !original.valid() {
                return Err(UNSUPPORTED.into());
            }
            let marker = editor.and_then(|draft| draft.geometry).unwrap_or(original);
            fields.insert("rect".into(), json!(marker.pdf(page)?));
            fields.insert("markerRect".into(), json!(marker));
        }
        Kind::TextMarkup => {
            if fields.get("subtype").and_then(Value::as_str) != Some("Highlight")
                || !fields.get("contents").is_some_and(Value::is_string)
                || !fields.get("opacity").is_some_and(|v| {
                    v.is_null() || v.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n))
                })
            {
                return Err(UNSUPPORTED.into());
            }
            let lines: Vec<Rect> =
                serde_json::from_value(fields.remove("quadPoints").ok_or(UNSUPPORTED)?)
                    .map_err(|_| UNSUPPORTED)?;
            let mut quads = Vec::new();
            for line in &lines {
                let [l, b, r, t] = line.pdf(page)?;
                quads.push([l, t, r, t, l, b, r, b]);
            }
            let bounds = lines
                .iter()
                .copied()
                .reduce(Rect::union)
                .ok_or(UNSUPPORTED)?;
            fields.insert("bounds".into(), json!(bounds));
            fields.insert("lines".into(), json!(lines));
            fields.insert("quads".into(), json!(quads));
        }
        _ => return Err(UNSUPPORTED.into()),
    }
    Ok(())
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
        || !payload.held_fields.is_empty()
        || !payload.metadata.is_empty()
        || payload.entities.is_empty()
    {
        return Err(UNSUPPORTED.into());
    }
    let mut recovered = Recovered {
        generation: payload.annotation_mutation_generation,
        ..Default::default()
    };
    let mut editors = BTreeMap::new();
    for draft in payload.drafts {
        if draft.kind != Kind::TextBox
            || draft.generation > MAX_SAFE
            || draft.text.encode_utf16().count() > MAX_TEXT
            || editors.insert(draft.annotation_id.clone(), draft).is_some()
        {
            return Err(UNSUPPORTED.into());
        }
    }
    let mut live = HashSet::new();
    for mut entity in payload.entities {
        let id = &entity.identity.id;
        // Consuming each entry also rejects duplicate and dangling ids.
        let fields = payload.changed_fields.remove(id).ok_or(UNSUPPORTED)?;
        let expected = changed(&entity)?;
        if id.trim().is_empty()
            || entity.materialized
            || !(0..=MAX_SAFE as i64).contains(&entity.revision)
            || entity.persisted_revision < -1
            || !entity.is_dirty()
            || fields.len() != expected.len()
            || fields.iter().map(String::as_str).collect::<BTreeSet<_>>()
                != expected.iter().copied().collect()
        {
            return Err(UNSUPPORTED.into());
        }
        let editor = editors.remove(id);
        if entity.deleted {
            let reference = entity.identity.pdf_ref.as_deref().ok_or(UNSUPPORTED)?;
            if editor.is_some()
                || entity.persisted_revision < 0
                || normalize_object_ref(Some(reference)).as_deref() != Some(reference)
            {
                return Err(UNSUPPORTED.into());
            }
        } else if entity.identity.pdf_ref.is_some()
            || entity.persisted_revision != -1
            || (editor.is_none() && !live.insert(entity.kind))
        {
            return Err(UNSUPPORTED.into());
        }
        let bounds = page(entity.page_index)
            .ok_or("Cannot locate an annotation in the recovered document")?;
        project(&mut entity, bounds, editor.as_ref())?;
        if let Some(editor) = editor {
            let owner = editor.owner_tab_id.unwrap_or_else(|| tab.to_owned());
            if entity.kind != editor.kind
                || editor.canonical_revision != entity.revision
                || owner.trim().is_empty()
                || recovered.notes.contains_key(&owner)
            {
                return Err(UNSUPPORTED.into());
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
                fields.insert("markerRect".into(), json!(marker));
                fields.insert("color".into(), json!("#111827"));
                fields.insert("rotation".into(), json!(0));
            }
            Kind::TextMarkup => {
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
    })
}
